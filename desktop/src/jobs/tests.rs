//! Lifecycle checks with real child processes. The engine is a stand-in
//! that speaks the `evb-engine run` protocol, so the checks can make it
//! slow, crash it or flood progress. It spawns no process of its own and
//! records its own process ID, so a check sees whether that process is gone.
//! Unix only: on Windows the engine runs under the Job Object launcher.
#![cfg(unix)]

use super::*;
use serde_json::json;
use std::{process::Command, time::Duration};

const FAKE_ENGINE: &str = r#"#!/usr/bin/env python3
import json, os, sys, time
request = json.loads(sys.stdin.readline())
scratch = request["scratch"]
options = request["job"]["options"]
if "pidFile" in options:
    with open(options["pidFile"], "w") as f:
        f.write(str(os.getpid()))
if "holdUntilReleased" in options:
    import fcntl
    with open(options["holdUntilReleased"], "rb") as gate:
        fcntl.flock(gate, fcntl.LOCK_SH)
    if options.get("failAfterGate"):
        sys.exit(3)
if request["job"]["kind"] == "ocr":
    if options.get("selectOnly"):
        print(json.dumps({"type": "result", "result": {"kind": "ocr", "report": {"outcome": "selected"}}}))
        sys.exit(0)
    if options["pages"]["pageCount"] == 1:
        os._exit(3)
    if options["pages"]["pageCount"] == 500:
        import signal
        if not os.path.exists(os.path.join(scratch, "done-399")):
            for n in range(400):
                open(os.path.join(scratch, "done-%d" % n), "w").close()
            print(json.dumps({"type":"progress","completed":400,"total":500}), flush=True)
            if options["interrupt"] == "crash":
                os._exit(3)
            if options["interrupt"] == "full":
                print(json.dumps({"type":"error","code":"io","message":"No space left on device"}))
                sys.exit(0)
            signal.pause()
        options.update(steps=500)
    else:
        options.update(steps=100, delayMs=100)
steps = options.get("steps", 1)
done = sum(1 for name in os.listdir(scratch) if name.startswith("done-"))
def emit(event):
    sys.stdout.write(json.dumps(event) + "\n")
    sys.stdout.flush()
for event in options.get("events", []):
    emit(event)
for step in range(done, steps):
    if step == options.get("crashOnce") and not os.path.exists(os.path.join(scratch, "crashed")):
        open(os.path.join(scratch, "crashed"), "w").close()
        os._exit(3)
    time.sleep(options.get("delayMs", 0) / 1000)
    if options.get("checkpoint", True):
        open(os.path.join(scratch, "done-%d" % step), "w").close()
    emit({"type": "progress", "completed": step + 1, "total": steps})
output = None
if options.get("output"):
    os.makedirs(os.path.join(scratch, "job"), exist_ok=True)
    with open(os.path.join(scratch, "job", "output"), "w") as f:
        f.write("pages %d" % steps)
    output = "job/output"
    if options.get("parts"):
        with open(os.path.join(scratch,"job","leaf-1-0.pdf"),"wb") as part:
            part.write(os.urandom(16*1024*1024))
            part.flush()
            os.fsync(part.fileno())
            with open(options["parts"],"w") as receipt:
                receipt.write(str(os.fstat(part.fileno()).st_blocks*512))
    if options.get("seal"):
        open(os.path.join(scratch,"job","record-1"),"w").close()
        os.chmod(os.path.join(scratch, "job"), 0o500)
        with open(options["seal"], "w") as receipt:
            receipt.write(os.path.join(scratch, output))
emit({"type": "result", "result": {"output": output, "kind": "fake", "report": {"resumedFrom": done, "cores": request.get("cores"), "memoryMb": request.get("memoryMb")}}})
"#;

struct Fixture {
    root: PathBuf,
    engine: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let base = env::temp_dir().join(format!("evb-jobs-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let engine = base.join("fake-engine");
        crate::test_exec::write_script(&engine, FAKE_ENGINE);
        Self {
            root: base.join("jobs"),
            engine,
        }
    }

    fn supervisor(&self, max_running: usize) -> Supervisor {
        self.supervisor_with_timeout(max_running, DEFAULT_INACTIVITY_TIMEOUT)
    }

    fn supervisor_with_timeout(
        &self,
        max_running: usize,
        inactivity_timeout: Duration,
    ) -> Supervisor {
        Supervisor::new(Config {
            engine: self.engine.clone(),
            root: self.root.clone(),
            max_running,
            inactivity_timeout,
        })
    }

    fn pid_file(&self, name: &str) -> PathBuf {
        self.root.parent().unwrap().join(format!("{name}.pid"))
    }

    /// Job scratch and checkpoint slots left under the root.
    fn leftovers(&self) -> Vec<PathBuf> {
        let mut left = Vec::new();
        for dir in [
            self.root.clone(),
            self.root.join(checkpoint::CHECKPOINTS_DIR),
        ] {
            if let Ok(entries) = fs::read_dir(&dir) {
                left.extend(
                    entries
                        .flatten()
                        .map(|entry| entry.path())
                        .filter(|path| !path.ends_with(checkpoint::CHECKPOINTS_DIR)),
                );
            }
        }
        left
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.root.parent().unwrap());
    }
}

fn spec(owner: OwnerId, options: Value, resumable: bool) -> Spec {
    Spec {
        owner,
        job: json!({ "kind": "fake", "options": options }),
        inputs: Vec::new(),
        storage: if resumable {
            Storage::Resume
        } else {
            Storage::Scratch
        },
    }
}

fn next(updates: &mpsc::Receiver<Update>) -> Update {
    updates
        .recv_timeout(Duration::from_secs(30))
        .expect("an update")
}

/// Waits for the job's ending, skipping progress.
fn ending(updates: &mpsc::Receiver<Update>) -> Update {
    loop {
        let update = next(updates);
        if !matches!(
            update.report,
            Report::Progress { .. } | Report::Started { .. }
        ) {
            return update;
        }
    }
}

fn read_pid(path: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(text) = fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "the engine never started");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Whether a process with this ID exists, zombies included.
fn alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[test]
fn cleanup_badges_follow_conversion_receipts_not_analysis_or_heartbeats() {
    use crate::scan::review::{PageRunState, Review};
    let events = [
        (0, 4, "analyzing", None),
        (1, 4, "analyzing", None),
        (2, 4, "analyzing", None),
        (3, 4, "analyzing", None),
        (4, 4, "analyzing", None),
        (0, 3, "converting", None),
        (1, 3, "converting", Some(1u32)),
        (2, 3, "converting", Some(3)),
        (3, 3, "converting", Some(4)),
        (3, 3, "converting", None),
    ];
    let wire: Vec<_> = events.iter().map(|(completed, total, phase, page)| {
        json!({"type":"progress", "completed":completed, "total":total, "phase":phase, "page":page})
    }).collect();
    let fixture = Fixture::new("scan-badge-phases");
    let mut review = Review::default();
    let options = crate::scan::settings::Options {
        preserve_original_quality: true,
        ..Default::default()
    };
    let serial = review.begin_run(vec![1, 3, 4], options).serial;
    assert_eq!(review.page_run_state(1, false), PageRunState::Idle);
    let mut observed = Vec::new();
    fixture
        .supervisor(1)
        .run_with_progress(
            spec(1, json!({"steps": 0, "events": wire}), false),
            &Stop::default(),
            &mut |progress| {
                assert!(review.run_progress(serial, &progress));
                let processed: Vec<_> = (1..=4)
                    .filter(|&p| review.page_run_state(p, p == 2) == PageRunState::Processed)
                    .collect();
                observed.push(processed);
            },
        )
        .unwrap();
    assert_eq!(
        observed.len(),
        events.len(),
        "every packet is a sign of life"
    );
    assert_eq!(
        observed,
        [
            vec![],
            vec![],
            vec![],
            vec![],
            vec![],
            vec![],
            vec![1],
            vec![1, 3],
            vec![1, 3, 4],
            vec![1, 3, 4],
        ]
    );
}

#[test]
fn finished_output_survives_an_unwritable_handoff_and_another_job() {
    use std::os::unix::fs::PermissionsExt;
    for resumable in [false, true] {
        let fixture = Fixture::new(&format!("handoff-{resumable}"));
        let supervisor = fixture.supervisor(1);
        let receipt = fixture.pid_file("written");
        let options = json!({"output":true, "seal":receipt});
        let run = || {
            let (sender, updates) = mpsc::channel();
            supervisor
                .submit(spec(1, options.clone(), resumable), sender)
                .unwrap();
            let result = ending(&updates).report;
            let path = PathBuf::from(fs::read_to_string(&receipt).unwrap());
            if path.exists() {
                fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o700))
                    .unwrap();
            }
            let Report::Completed {
                output: Some(output),
                ..
            } = result
            else {
                panic!("the finished file must not need another rename");
            };
            assert_eq!(output.path, path);
            output
        };
        let first = run();
        supervisor.sweep();
        let second = run();
        assert_ne!(first.path, second.path);
        drop(second);
        assert_eq!(fs::read_to_string(&first.path).unwrap(), "pages 1");
        drop(first);
        cleanup_done();
        assert!(fixture.leftovers().is_empty());
    }
}

#[test]
fn a_job_reports_progress_and_hands_over_its_output() {
    let fixture = Fixture::new("complete");
    let supervisor = fixture.supervisor(2);
    let (sender, updates) = mpsc::channel();
    let id = supervisor
        .submit(spec(1, json!({"steps": 3, "output": true}), false), sender)
        .unwrap();
    assert!(matches!(
        next(&updates).report,
        Report::Started { resumed: false, .. }
    ));
    for step in 1..=3 {
        let update = next(&updates);
        assert_eq!(update.job, id);
        assert!(
            matches!(update.report, Report::Progress(Progress { completed, total: 3, .. }) if completed == step)
        );
    }
    let Report::Completed { output, report } = next(&updates).report else {
        panic!("completed")
    };
    let output = output.expect("an output");
    assert_eq!(fs::read_to_string(&output.path).unwrap(), "pages 3");
    assert_eq!(report["resumedFrom"], 0);
    // Only the output's own scratch is left, and it goes with the output.
    assert_eq!(fixture.leftovers().len(), 1);
    drop(output);
    cleanup_done();
    assert!(fixture.leftovers().is_empty(), "{:?}", fixture.leftovers());
    assert_eq!(supervisor.running(), 0);
}

#[test]
fn a_cancelled_job_leaves_no_child_and_no_scratch() {
    for resumable in [false, true] {
        let fixture = Fixture::new(&format!("cancel-{resumable}"));
        let supervisor = fixture.supervisor(2);
        let pid_file = fixture.pid_file("engine");
        let (sender, updates) = mpsc::channel();
        let options = json!({"steps": 10_000, "delayMs": 5, "pidFile": pid_file});
        let id = supervisor
            .submit(spec(1, options, resumable), sender)
            .unwrap();
        let pid = read_pid(&pid_file);
        // The process the attempt owns is the engine itself.
        assert!(matches!(next(&updates).report, Report::Started { engine, .. } if engine == pid));
        assert!(matches!(next(&updates).report, Report::Progress { .. }));
        assert!(alive(pid));

        assert!(supervisor.cancel(id));
        let update = ending(&updates);
        assert!(matches!(update.report, Report::Cancelled));
        // Cancelled is the last report, and it means the engine is reaped
        // and its scratch or checkpoint gone.
        assert!(updates.recv_timeout(Duration::from_millis(200)).is_err());
        assert!(!alive(pid), "engine {pid} survived the cancel");
        assert!(fixture.leftovers().is_empty(), "{:?}", fixture.leftovers());
        assert!(
            !supervisor.cancel(id),
            "an ended job is not cancelled again"
        );
    }
}

/// More inputs than the pipe holds, for an engine that hangs before it reads any.
#[test]
fn cancel_ends_an_engine_that_never_reads_its_request() {
    for resumable in [false, true] {
        let fixture = Fixture::new(&format!("deaf-{resumable}"));
        crate::test_exec::write_script(&fixture.engine, "#!/bin/sh\nexec sleep 60\n");
        let supervisor = fixture.supervisor(1);
        let (sender, updates) = mpsc::channel();
        let mut spec = spec(1, json!({}), resumable);
        spec.inputs = (0..4000)
            .map(|page| PathBuf::from(format!("/scans/{page}/{}", "x".repeat(200))))
            .collect();
        let id = supervisor.submit(spec, sender).unwrap();
        let Report::Started { engine, .. } = next(&updates).report else {
            panic!("the engine is not handed over");
        };
        assert!(alive(engine));
        assert!(!fixture.leftovers().is_empty());

        assert!(supervisor.cancel(id));
        assert!(matches!(ending(&updates).report, Report::Cancelled));
        assert!(!alive(engine), "engine {engine} survived the cancel");
        assert!(fixture.leftovers().is_empty(), "{:?}", fixture.leftovers());
    }
}

#[test]
fn reports_of_a_cancelled_attempt_are_dropped() {
    let fixture = Fixture::new("stale");
    let supervisor = fixture.supervisor(1);
    let (sender, updates) = mpsc::channel();
    // A flood of progress.
    let id = supervisor
        .submit(
            spec(1, json!({"steps": 2_000_000, "checkpoint": false}), true),
            sender,
        )
        .unwrap();
    assert!(matches!(next(&updates).report, Report::Started { .. }));
    let first = next(&updates);
    assert!(matches!(first.report, Report::Progress { .. }));
    // Hold the supervisor while progress piles up behind it, as a busy
    // process would, and stop the job before letting go: everything the
    // attempt reported meanwhile now arrives after its stop.
    {
        let mut state = supervisor.shared.lock();
        let (waiting, notify) = &supervisor.shared.report_waiting;
        let guard = waiting.lock().unwrap();
        let (guard, _) = notify
            .wait_timeout_while(guard, Duration::from_secs(30), |count| *count == 0)
            .unwrap();
        assert!(
            *guard > 0,
            "the engine did not queue a report while the supervisor lock was held"
        );
        drop(guard);
        assert!(supervisor.shared.stop(&mut state, id, false));
    }
    let cancelled = ending(&updates);
    assert!(matches!(cancelled.report, Report::Cancelled));
    assert_eq!(cancelled.attempt, first.attempt);
    assert!(
        supervisor.stale_reports() > 0,
        "the flood was cut at the stop"
    );

    // A new attempt reports only as itself; nothing of the old one follows.
    let attempt = supervisor.retry(id).unwrap();
    assert_ne!(attempt, first.attempt);
    let started = next(&updates);
    assert_eq!(started.attempt, attempt);
    // The cancel discarded the checkpoint, so this attempt starts fresh.
    assert!(matches!(
        started.report,
        Report::Started { resumed: false, .. }
    ));
    supervisor.cancel(id);
    loop {
        let update = next(&updates);
        assert_eq!(update.attempt, attempt);
        if matches!(update.report, Report::Cancelled) {
            break;
        }
    }
    assert!(fixture.leftovers().is_empty(), "{:?}", fixture.leftovers());
}

/// One place, a long job in it and another one waiting for it.
fn one_place_taken(fixture: &Fixture) -> (Supervisor, mpsc::Receiver<Update>, [JobId; 2]) {
    let supervisor = fixture.supervisor(1);
    let (sender, updates) = mpsc::channel();
    let long = || spec(1, json!({"steps": 10_000, "delayMs": 5}), false);
    let ids = [(); 2].map(|()| supervisor.submit(long(), sender.clone()).unwrap());
    while !matches!(next(&updates).report, Report::Started { .. }) {}
    (supervisor, updates, ids)
}

/// Whether the long jobs are as `one_place_taken` left them: one runs and one waits.
fn long_jobs_stay(supervisor: &Supervisor, ids: [JobId; 2]) -> bool {
    let jobs = supervisor.active_jobs();
    let phase = |id| jobs.iter().find(|job| job.id == id).map(|job| job.phase);
    ids.map(phase) == [Some(Phase::Running), Some(Phase::Queued)]
}

#[test]
fn quit_reaps_optional_ocr_without_counting_it_as_a_job() {
    for kind in ["ocr-language", "ocr-scan-language"] {
        let fixture = Fixture::new(kind);
        let pid_file = fixture.pid_file("ignored");
        crate::test_exec::write_script(
            &fixture.engine,
            &format!(
                "#!/bin/sh\necho $$ > '{}'\nexec sleep 60\n",
                pid_file.display()
            ),
        );
        let supervisor = fixture.supervisor(1);
        let worker = supervisor.clone();
        let request = Arc::new(AtomicBool::new(true));
        let pending = Arc::downgrade(&request);
        let task = thread::spawn(move || {
            worker.probe_language(
                &pending,
                &[],
                json!({"kind":kind,"options":[2,3]}),
                Instant::now() + Duration::from_secs(30),
            )
        });
        let pid = read_pid(&pid_file);
        assert!(supervisor.active_jobs().is_empty());
        assert_eq!(supervisor.running(), 0);
        let clean = supervisor.stop_all(true, Instant::now() + shutdown::Clocks::BASE.step);
        let survived = alive(pid);
        request.store(false, Ordering::Relaxed);
        assert!(task.join().unwrap().is_none());
        assert!(clean && !survived, "{kind} was not reaped by shutdown");
    }
}

#[test]
fn optional_text_and_scan_share_one_slot() {
    let fixture = Fixture::new("one-optional");
    let supervisor = fixture.supervisor(1);
    let request = Arc::new(AtomicBool::new(true));
    assert!(supervisor.admit_probe(Arc::downgrade(&request)));
    for kind in ["ocr-language", "ocr-scan-language"] {
        let pid = fixture.pid_file(kind);
        let job = json!({"kind":kind,"options":{"pidFile":pid}});
        let other = Arc::new(AtomicBool::new(true));
        assert!(
            supervisor
                .probe_language(
                    &Arc::downgrade(&other),
                    &[],
                    job,
                    Instant::now() + Duration::from_secs(5)
                )
                .is_none()
        );
        assert!(!pid.exists());
    }
}

fn failed_probe_exit(reader_failure: bool) {
    use crate::engine::watch;
    let fixture = Fixture::new(if reader_failure {
        "no-reader"
    } else {
        "late-reap"
    });
    crate::test_exec::write_script(&fixture.engine, "#!/bin/sh\nexec sleep 60\n");
    let supervisor = fixture.supervisor(1);
    let request = Arc::new(AtomicBool::new(true));
    watch::FAIL_READER.set(reader_failure);
    watch::FAIL_KILL.set(true);
    let result = supervisor.probe_language(
        &Arc::downgrade(&request),
        &[],
        json!({"kind":"ocr-scan-language","options":[2,3]}),
        Instant::now() + Duration::from_secs(1),
    );
    let pid = watch::FAILED_PID.take();
    assert_ne!(pid, 0);
    // SAFETY: waitpid checks only our child and WNOHANG never blocks. If the
    // probe returned with a live child, clean it up before failing the test.
    let status = unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) };
    if status == 0 {
        // SAFETY: waitpid established ownership and no other reaper is running.
        unsafe {
            libc::kill(pid as i32, libc::SIGKILL);
            libc::waitpid(pid as i32, std::ptr::null_mut(), 0);
        }
    }
    assert_eq!(status, -1, "child survived failed termination");
    assert_eq!(
        io::Error::last_os_error().raw_os_error(),
        Some(libc::ECHILD)
    );
    assert!(result.is_none());
    assert!(
        supervisor.stop_all(true, Instant::now()),
        "reaped child still registered"
    );
}

#[test]
fn a_probe_recovers_after_an_unconfirmed_exit() {
    failed_probe_exit(false);
}

#[test]
fn reader_creation_failure_keeps_ownership_until_exit() {
    failed_probe_exit(true);
}

#[test]
fn a_probe_never_queues_or_blocks_a_real_job() {
    let fixture = Fixture::new("ocr-probe");
    let supervisor = fixture.supervisor(1);
    let request = Arc::new(AtomicBool::new(true));
    let pending = Arc::downgrade(&request);
    let worker = supervisor.clone();
    let pid_file = fixture.pid_file("scan");
    let job = json!({"kind":"ocr-scan-language","options":{"pidFile":pid_file,"delayMs":60000}});
    let task = thread::spawn(move || {
        worker.probe_language(&pending, &[], job, Instant::now() + Duration::from_secs(30))
    });
    let pid = read_pid(&pid_file);
    assert!(!supervisor.admit_probe(Weak::new()));
    let (tx, rx) = mpsc::channel();
    supervisor
        .submit(spec(1, json!({"steps":10000,"delayMs":5}), false), tx)
        .unwrap();
    while !matches!(next(&rx).report, Report::Started { .. }) {}
    assert!(supervisor.probe_interrupted());
    assert!(task.join().unwrap().is_none());
    assert!(!alive(pid));
    assert!(!supervisor.admit_probe(Weak::new()));
    assert!(supervisor.stop_all(false, Instant::now() + Duration::from_secs(20)));
}

/// A Save waits for this read, and a long job can take hours.
#[test]
fn the_annotations_a_save_needs_are_read_while_a_long_job_has_the_only_place() {
    let fixture = Fixture::new("short-beside-long");
    let (supervisor, _updates, long) = one_place_taken(&fixture);
    let (sender, read) = mpsc::channel();
    let reader = supervisor.clone();
    thread::spawn(move || {
        let stop = Stop::default();
        let path = Path::new("opened.pdf");
        let result = crate::pilot_edit::kinds::read_inventory_in(&reader, path, 1, 2, &stop, 10);
        let _ = sender.send(result.map(drop));
    });
    let result = read
        .recv_timeout(Duration::from_secs(20))
        .expect("the read ends beside the long job");
    // The stand-in ran, and it writes no annotations.
    assert_eq!(result.unwrap_err().message, "Missing annotation parse");
    assert!(long_jobs_stay(&supervisor, long));
    assert!(supervisor.stop_all(false, Instant::now() + Duration::from_secs(20)));
}

#[test]
fn only_one_short_job_at_a_time_runs_beyond_the_limit() {
    let fixture = Fixture::new("short-limit");
    let (supervisor, _updates, long) = one_place_taken(&fixture);
    let path = fixture.pid_file("gate");
    let gate = fs::File::create(&path).unwrap();
    gate.lock().unwrap();
    let readers = [2, 3].map(|owner| {
        let supervisor = supervisor.clone();
        let held = spec(owner, json!({"holdUntilReleased": path}), false);
        thread::spawn(move || supervisor.run_short(held, &Stop::default()).is_ok())
    });
    let end = Instant::now() + Duration::from_secs(20);
    while supervisor.active_jobs().len() < 4 {
        assert!(Instant::now() < end, "both short jobs are known");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(supervisor.running(), 2);
    drop(gate);
    assert!(readers.into_iter().all(|reader| reader.join().unwrap()));
    assert!(long_jobs_stay(&supervisor, long));
    assert_eq!(supervisor.running(), 1);
    assert!(supervisor.stop_all(false, Instant::now() + Duration::from_secs(20)));
}

/// The long job keeps what it was promised, so the two together stay within the free memory.
#[test]
fn a_short_job_beyond_the_limit_takes_no_memory_promised_to_the_long_one() {
    let fixture = Fixture::new("short-memory");
    let (supervisor, _updates, long) = one_place_taken(&fixture);
    let promised = supervisor.shared.lock().jobs[&long[0]].granted_mb;
    let short = spec(2, json!({}), false);
    let (_, report) = supervisor.run_short(short, &Stop::default()).unwrap();
    let granted = report["memoryMb"].as_u64().unwrap();
    // The free memory moves a little between the two starts; an equal share would be a half.
    assert!(
        granted >= 1 && granted <= (promised / 4).max(512),
        "{granted} beside {promised}"
    );
    // With the long jobs gone, nothing is promised to anybody.
    assert!(supervisor.stop_all(false, Instant::now() + Duration::from_secs(20)));
    let state = supervisor.shared.lock();
    assert_eq!(
        state.jobs.values().map(|job| job.granted_mb).sum::<u64>(),
        0
    );
}

/// A damaged file can end the read at any point, and the user can close it meanwhile.
#[test]
fn a_short_job_that_fails_or_is_stopped_gives_its_place_back_at_once() {
    let fixture = Fixture::new("short-place");
    let (supervisor, _updates, long) = one_place_taken(&fixture);
    let path = fixture.pid_file("gate");
    let gate = fs::File::create(&path).unwrap();
    let place_is_free = || {
        assert_eq!(supervisor.running(), 1);
        let next = supervisor.run_short(spec(3, json!({}), false), &Stop::default());
        assert!(next.is_ok());
        assert!(long_jobs_stay(&supervisor, long));
    };
    let crash = json!({"holdUntilReleased": path, "failAfterGate": true});
    let failed = supervisor.run_short(spec(2, crash, false), &Stop::default());
    assert!(matches!(failed, Err(Some(_))));
    place_is_free();

    gate.lock().unwrap();
    let stop = Stop::default();
    let reader = {
        let (supervisor, stop) = (supervisor.clone(), stop.clone());
        let held = spec(2, json!({"holdUntilReleased": path}), false);
        thread::spawn(move || supervisor.run_short(held, &stop))
    };
    let end = Instant::now() + Duration::from_secs(20);
    while supervisor.running() < 2 {
        assert!(Instant::now() < end, "the short job runs");
        thread::sleep(Duration::from_millis(5));
    }
    stop.stop();
    assert!(matches!(reader.join().unwrap(), Err(None)));
    place_is_free();
    assert!(supervisor.stop_all(false, Instant::now() + Duration::from_secs(20)));
}

#[test]
fn a_crashed_engine_keeps_its_checkpoint_and_a_retry_resumes() {
    let fixture = Fixture::new("crash");
    let supervisor = fixture.supervisor(1);
    let (sender, updates) = mpsc::channel();
    let options = json!({"steps": 4, "crashOnce": 2, "output": true});
    let id = supervisor.submit(spec(1, options, true), sender).unwrap();
    let Report::Failed { error, retryable } = ending(&updates).report else {
        panic!("failed")
    };
    assert_eq!(error.code, "exited");
    assert!(retryable);
    // The slot is kept; no other scratch is.
    assert_eq!(fixture.leftovers().len(), 1);

    supervisor.retry(id).unwrap();
    assert!(matches!(
        next(&updates).report,
        Report::Started { resumed: true, .. }
    ));
    let Report::Completed { output, report } = ending(&updates).report else {
        panic!("completed")
    };
    assert_eq!(report["resumedFrom"], 2);
    drop(output);
    cleanup_done();
    assert!(fixture.leftovers().is_empty(), "{:?}", fixture.leftovers());
    assert!(supervisor.forget(id));
}

#[test]
fn one_limit_holds_across_windows() {
    let fixture = Fixture::new("limit");
    let supervisor = fixture.supervisor(2);
    let (sender, updates) = mpsc::channel();
    let slow = || json!({"steps": 10_000, "delayMs": 5});
    let mut ids = Vec::new();
    for owner in [1, 2, 1, 2] {
        ids.push(
            supervisor
                .submit(spec(owner, slow(), false), sender.clone())
                .unwrap(),
        );
    }
    let mut started = Vec::new();
    while started.len() < 2 {
        let update = next(&updates);
        if matches!(update.report, Report::Started { .. }) {
            started.push(update.job);
        }
    }
    started.sort();
    assert_eq!(started, ids[..2]);
    assert_eq!(supervisor.running(), 2);

    // Closing window 1 cancels its running and its queued job, which frees
    // a slot for window 2's queued job.
    supervisor.cancel_owner(1);
    let mut cancelled = Vec::new();
    let mut later = Vec::new();
    while cancelled.len() < 2 || later.is_empty() {
        let update = next(&updates);
        match update.report {
            Report::Cancelled => cancelled.push(update.job),
            Report::Started { .. } => later.push(update.job),
            _ => {}
        }
        assert!(supervisor.running() <= 2);
    }
    cancelled.sort();
    assert_eq!(cancelled, [ids[0], ids[2]]);
    assert_eq!(later, [ids[3]]);

    assert!(supervisor.stop_all(false, Instant::now() + Duration::from_secs(20)));
    assert_eq!(supervisor.running(), 0);
    let refused = supervisor
        .submit(spec(1, slow(), false), sender.clone())
        .unwrap_err();
    assert_eq!(refused.code, "shutting-down");
    // A held quit makes the application usable again.
    supervisor.reopen();
    let id = supervisor.submit(spec(1, slow(), false), sender).unwrap();
    supervisor.cancel(id);
    loop {
        let update = ending(&updates);
        if update.job == id && matches!(update.report, Report::Cancelled) {
            break;
        }
    }
    assert!(fixture.leftovers().is_empty(), "{:?}", fixture.leftovers());
}

#[gpui::test]
fn an_open_app_sweeps_now_and_then(cx: &mut gpui::TestAppContext) {
    let fixture = Fixture::new("now-and-then");
    let supervisor = fixture.supervisor(1);
    // Its job let it go while another program held a file in it.
    let left = fixture
        .root
        .join(format!("{}1-0-1", super::scratch::PREFIX));
    fs::create_dir_all(&left).unwrap();
    fs::write(left.join(super::scratch::OWNER_FILE), b"").unwrap();
    let executor = cx.executor();
    executor
        .spawn(super::keep_swept(supervisor, executor.clone()))
        .detach();
    for _ in 0..2 {
        cx.run_until_parked();
        assert!(left.is_dir());
        executor.advance_clock(super::SWEEP_EVERY / 2);
    }
    cx.run_until_parked();
    assert!(!left.exists());
}

#[test]
fn ocr_keeps_the_exact_workspace_of_each_identical_book() {
    let fixture = Fixture::new("ocr-keep-identical");
    crate::test_exec::write_script(
        &fixture.engine,
        r#"#!/usr/bin/env python3
import json, signal, sys
from pathlib import Path
r = json.loads(sys.stdin.readline())
folder = Path(r["scratch"])
checkpoint = folder / "recognized"
if not r["job"]["options"].get("finishedOnly"):
    checkpoint.write_text(Path(r["inputs"][0]).name)
    name = checkpoint.read_text()
    print(json.dumps({"type":"progress", "completed":500 if name.startswith("last") else 400, "total":500, "phase":"ocr-words"}), flush=True)
    if name != "last-racing.pdf":
        signal.pause()
(folder / "output").write_text(checkpoint.read_text())
print(json.dumps({"type":"result", "result":{"output":"output","report":{"outcome":"written"}}}))
"#,
    );
    let supervisor = fixture.supervisor(2);
    let start = |owner, name: &str| {
        let input = fixture.engine.with_file_name(name);
        fs::write(&input, b"identical books").unwrap();
        let spec = Spec {
            owner,
            job: json!({"kind":"ocr","options":{"pages":{"pageCount":500}}}),
            inputs: vec![input],
            storage: Storage::Resume,
        };
        let stop = Stop::default();
        let reader = stop.clone();
        let jobs = supervisor.clone();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let (output, _) = jobs
                .run_with_progress(spec, &reader, &mut |progress| {
                    if progress.phase.as_deref() == Some("ocr-words") {
                        tx.send(()).unwrap();
                    }
                })
                .unwrap();
            fs::read_to_string(&output.unwrap().path).unwrap()
        });
        rx.recv_timeout(Duration::from_secs(30)).unwrap();
        (stop, worker)
    };
    let (first, a) = start(1, "first.pdf");
    let (second, b) = start(2, "second.pdf");
    second.keep_ocr();
    second.keep_ocr();
    assert_eq!(b.join().unwrap(), "second.pdf");
    first.keep_ocr();
    assert_eq!(a.join().unwrap(), "first.pdf");
    // A reader paused at the last page and one exiting concurrently both
    // return a single candidate to the original caller.
    for name in ["last-paused.pdf", "last-racing.pdf"] {
        let (last, result) = start(3, name);
        last.keep_ocr();
        assert_eq!(result.join().unwrap(), name);
        assert!(supervisor.active_jobs().is_empty());
    }
}

#[test]
fn interrupted_ocr_resumes_the_same_500_page_job_after_restart() {
    for interrupt in ["cancel", "quit", "crash", "full"] {
        let fixture = Fixture::new(&format!("ocr-resume-{interrupt}"));
        let job = || Spec {
            owner: 1,
            job: json!({"kind":"ocr","options":{"pages":{"pageCount":500},"interrupt":interrupt}}),
            inputs: vec![],
            storage: Storage::Resume,
        };
        let first = fixture.supervisor(1);
        let (tx, rx) = mpsc::channel();
        let id = first.submit(job(), tx).unwrap();
        assert!(matches!(
            next(&rx).report,
            Report::Started { resumed: false, .. }
        ));
        assert!(matches!(next(&rx).report, Report::Progress(_)));
        match interrupt {
            "cancel" => {
                assert!(first.cancel(id));
                assert!(matches!(ending(&rx).report, Report::Cancelled));
            }
            "quit" => {
                assert!(first.stop_all(true, Instant::now() + Duration::from_secs(20)));
                assert!(matches!(ending(&rx).report, Report::Cancelled));
            }
            _ => assert!(matches!(ending(&rx).report, Report::Failed { .. })),
        }
        drop(first);
        if interrupt == "cancel" {
            assert!(fixture.leftovers().is_empty());
            continue;
        }

        let restarted = fixture.supervisor(1);
        assert_eq!(restarted.sweep(), (0, 0));
        let (tx, rx) = mpsc::channel();
        let id = restarted.submit(job(), tx).unwrap();
        if !matches!(next(&rx).report, Report::Started { resumed: true, .. }) {
            restarted.cancel(id);
            let _ = ending(&rx);
            panic!("restart did not find the 400 saved pages");
        }
        let Report::Completed { report, .. } = ending(&rx).report else {
            panic!("resume failed")
        };
        assert_eq!(report["resumedFrom"], 400);
        assert!(fixture.leftovers().is_empty());
    }
}

#[test]
fn shutdown_keeps_a_checkpoint_for_the_next_session() {
    let fixture = Fixture::new("next-session");
    let pid_file = fixture.pid_file("engine");
    let options = json!({"steps": 10_000, "delayMs": 5, "pidFile": pid_file});
    {
        let supervisor = fixture.supervisor(1);
        let (sender, updates) = mpsc::channel();
        supervisor
            .submit(spec(1, options.clone(), true), sender)
            .unwrap();
        assert!(matches!(
            next(&updates).report,
            Report::Started { resumed: false, .. }
        ));
        assert!(matches!(next(&updates).report, Report::Progress { .. }));
        let pid = read_pid(&pid_file);
        assert!(supervisor.stop_all(true, Instant::now() + Duration::from_secs(20)));
        assert!(matches!(ending(&updates).report, Report::Cancelled));
        assert!(!alive(pid));
    }
    // The next session's sweep keeps the young slot, and the job resumes.
    let supervisor = fixture.supervisor(1);
    assert_eq!(supervisor.sweep(), (0, 0));
    let (sender, updates) = mpsc::channel();
    let id = supervisor.submit(spec(1, options, true), sender).unwrap();
    assert!(matches!(
        next(&updates).report,
        Report::Started { resumed: true, .. }
    ));
    supervisor.cancel(id);
    assert!(matches!(ending(&updates).report, Report::Cancelled));
    assert!(fixture.leftovers().is_empty(), "{:?}", fixture.leftovers());
}

/// PR-P07: a job that keeps reporting progress completes past the timeout window,
/// whereas a stalled job times out, reaps its child and cleans up non-resumable scratch.
#[test]
fn stalled_job_times_out_and_reaps_child_while_active_progress_resets_timer() {
    let fixture = Fixture::new("inactivity-timeout");
    let supervisor = fixture.supervisor_with_timeout(1, Duration::from_secs(3));

    // The limit also covers the start of the engine, which takes long on a busy machine.
    // Active job: 5 steps × 800 ms = 4 s total > 3 s limit, but each step resets the timer.
    let (sender, updates) = mpsc::channel();
    supervisor
        .submit(
            spec(
                1,
                json!({"steps": 5, "delayMs": 800, "checkpoint": false}),
                false,
            ),
            sender,
        )
        .unwrap();
    let done = ending(&updates);
    let Report::Completed { report, .. } = done.report else {
        panic!("active job should complete when progress resets inactivity timer");
    };
    // PR-P08: verify live `cores` and `memoryMb` were delivered on the job request.
    assert!(report["cores"].as_u64().is_some_and(|c| c >= 1));
    assert!(report["memoryMb"].as_u64().is_some_and(|m| m >= 512));

    // Stalled job: sleeps far longer than the limit before it emits progress.
    let pid_file = fixture.pid_file("stalled");
    let (sender, updates) = mpsc::channel();
    supervisor
        .submit(
            spec(
                1,
                json!({"steps": 1, "delayMs": 60_000, "pidFile": pid_file, "checkpoint": false}),
                false,
            ),
            sender,
        )
        .unwrap();
    let pid = read_pid(&pid_file);
    let timed_out = ending(&updates);
    match timed_out.report {
        Report::Failed { error, retryable } => {
            assert_eq!(error.code, "timeout");
            assert!(!retryable);
        }
        _ => panic!("stalled job must fail with timeout"),
    }
    assert!(!alive(pid), "timed-out engine {pid} must be reaped");
    assert!(fixture.leftovers().is_empty(), "{:?}", fixture.leftovers());
}

#[test]
fn active_jobs_reports_running_pid_progress_and_clears_on_end() {
    let fixture = Fixture::new("active-jobs");
    let supervisor = fixture.supervisor(1);
    let pid_file = fixture.pid_file("active");
    let gate_path = fixture.pid_file("active-gate");
    let gate = fs::File::create(&gate_path).unwrap();
    gate.lock().unwrap();
    let (sender, updates) = mpsc::channel();
    let id = supervisor
        .submit(
            spec(
                7,
                json!({
                    "steps": 3,
                    "holdUntilReleased": gate_path,
                    "pidFile": pid_file,
                    "checkpoint": false
                }),
                false,
            ),
            sender,
        )
        .unwrap();
    let Report::Started { engine, .. } = next(&updates).report else {
        panic!("expected started report for job {id}");
    };
    let pid = read_pid(&pid_file);
    assert_eq!(engine, pid);
    let jobs = supervisor.active_jobs();
    assert!(
        jobs.iter()
            .any(|j| j.id == id && j.engine_pid == Some(pid) && j.phase == Phase::Running),
        "expected running job {id} with pid {pid}, got {jobs:?}"
    );
    gate.unlock().unwrap();
    drop(gate);
    let done = ending(&updates);
    assert!(matches!(done.report, Report::Completed { .. }));
    assert!(
        supervisor.active_jobs().is_empty(),
        "completed jobs must leave active_jobs()"
    );
}

#[test]
fn ocr_panic_during_engine_progress_releases_the_job_under_the_app_hook() {
    use crate::ocr::{chooser::Pages, models::Models, run};
    const CHILD: &str = "EVB_TEST_OCR_HOOK";
    if env::var_os(CHILD).is_none() {
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "jobs::tests::ocr_panic_during_engine_progress_releases_the_job_under_the_app_hook",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }
    crate::install_panic_hook();
    let fixture = Fixture::new("ocr-panic");
    let supervisor = fixture.supervisor(1);
    let input = fixture.engine.with_extension("pdf");
    fs::write(&input, b"fake input").unwrap();
    let (tx, rx) = mpsc::channel();
    let active = supervisor.clone();
    let _handle = run::start(
        run::Request {
            basis: crate::pilot_edit::PilotEdit::new(input.clone(), None)
                .ocr_basis()
                .unwrap()
                .into(),
            pages: Pages::All { count: 2 },
            settings: Default::default(),
            owner: 1,
        },
        Models::new(fixture.root.join("models")),
        supervisor.clone(),
        move |event| match event {
            run::Event::Phase(run::Phase::Processing { done: 1, .. }) => {
                let pid = active.active_jobs()[0].engine_pid.unwrap();
                tx.send(Ok(pid)).unwrap();
                panic!("recognition progress failed");
            }
            run::Event::Finished(finish) => tx.send(Err(finish)).unwrap(),
            _ => {}
        },
    )
    .unwrap();
    let Ok(pid) = rx.recv_timeout(Duration::from_secs(20)).unwrap() else {
        panic!("no progress")
    };
    assert!(matches!(rx.recv_timeout(Duration::from_secs(20)).unwrap(),
            Err(run::Finish::Failed { code, .. }) if code == "worker-crashed"));
    let shared = &supervisor.shared;
    let (state, _) = shared
        .settled
        .wait_timeout_while(shared.lock(), Duration::from_secs(5), |state| {
            state.running > 0
        })
        .unwrap();
    assert!(state.jobs.is_empty());
    drop(state);
    assert!(!alive(pid));
    assert!(!supervisor.prevents_idle_sleep());
    assert!(fixture.leftovers().is_empty());
}

#[test]
fn ocr_distinguishes_supervisor_cancellation_from_engine_exit() {
    use crate::ocr::{chooser::Pages, models::Models, run};

    let fixture = Fixture::new("ocr-ending");
    let supervisor = fixture.supervisor(1);
    let input = fixture.engine.with_extension("pdf");
    fs::write(&input, b"unused by fake OCR").unwrap();
    for count in [1, 2] {
        let (tx, rx) = mpsc::channel();
        let jobs = supervisor.clone();
        let _handle = run::start(
            run::Request {
                basis: crate::pilot_edit::PilotEdit::new(input.clone(), None)
                    .ocr_basis()
                    .unwrap()
                    .into(),
                pages: Pages::All { count },
                settings: Default::default(),
                owner: 1,
            },
            Models::new(fixture.root.join("models")),
            supervisor.clone(),
            move |event| match event {
                run::Event::Phase(run::Phase::Processing { done: 1, .. }) => {
                    let active = jobs.active_jobs();
                    assert!(jobs.cancel(active[0].id));
                }
                run::Event::Finished(finish) => tx.send(finish).unwrap(),
                run::Event::Phase(_) => {}
            },
        )
        .unwrap();
        let finish = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        if count == 1 {
            assert!(matches!(finish, run::Finish::Failed { code, outline }
                if code == "engine" && !outline.errors.is_empty()));
        } else {
            assert!(matches!(finish, run::Finish::Cancelled));
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn q75_app_scratch_root_is_scoped_to_the_current_user() {
    use std::os::unix::fs::MetadataExt;

    // SAFETY: geteuid takes no arguments.
    let uid = unsafe { libc::geteuid() };
    let current = super::root();
    let other = std::env::temp_dir().join(format!("evb-viewer-next-jobs-{}", uid ^ 1));
    assert_eq!(
        current,
        std::env::temp_dir().join(format!("evb-viewer-next-jobs-{uid}"))
    );
    assert_ne!(current, other);

    let fixture = crate::store::testing::scratch("job-root");
    let root = fixture.join(current.file_name().unwrap());
    let scratch = super::scratch::OwnedScratch::create(&root).unwrap();
    let meta = std::fs::symlink_metadata(&root).unwrap();
    assert_eq!(meta.uid(), uid);
    assert_eq!(meta.mode() & 0o777, 0o700);
    assert_eq!(super::scratch::sweep(&root), 0);
    drop(scratch);
    std::fs::remove_dir_all(fixture).unwrap();
}

#[gpui::test]
fn long_jobs_share_one_idle_sleep_blocker_until_the_last_worker_settles(
    cx: &mut gpui::TestAppContext,
) {
    // A worker's end wakes the app's task from its own thread.
    cx.executor().allow_parking();
    let fixture = Fixture::new("idle-sleep");
    let supervisor = fixture.supervisor(3);
    cx.update(|cx| {
        crate::application::stay_awake_for_jobs(std::future::ready(Some(supervisor.clone())), cx)
    });
    cx.run_until_parked();
    assert_eq!(cx.active_idle_sleep_preventions(), 0);

    let submit = |kind: &str, owner, mut options: Value| {
        let path = fixture.pid_file(kind);
        let gate = fs::File::create(&path).unwrap();
        gate.lock().unwrap();
        options["holdUntilReleased"] = json!(path);
        let (send, recv) = mpsc::channel();
        let mut job = spec(owner, options, false);
        job.job["kind"] = json!(kind);
        let id = supervisor.submit(job, send).unwrap();
        assert!(matches!(next(&recv).report, Report::Started { .. }));
        (gate, recv, id)
    };
    let (preview, p, pid) = submit("scan-convert", 5, json!({"preview": 1}));
    cx.run_until_parked();
    assert_eq!(
        cx.active_idle_sleep_preventions(),
        0,
        "a thumbnail-sized preview is not a durable cleanup"
    );
    drop(preview);
    assert!(matches!(ending(&p).report, Report::Completed { .. }));
    assert!(supervisor.forget(pid));

    let (done, a, aid) = submit("images-to-pdf", 1, json!({}));
    let (_closing, b, bid) = submit("optimize", 2, json!({}));
    cx.run_until_parked();
    assert_eq!(
        cx.active_idle_sleep_preventions(),
        1,
        "overlapping windows share one blocker"
    );
    drop(done);
    assert!(matches!(ending(&a).report, Report::Completed { .. }));
    assert!(supervisor.forget(aid));
    cx.run_until_parked();
    assert_eq!(cx.active_idle_sleep_preventions(), 1);
    supervisor.cancel_owner(2);
    assert!(matches!(ending(&b).report, Report::Cancelled));
    assert!(supervisor.forget(bid));
    cx.run_until_parked();
    assert_eq!(cx.active_idle_sleep_preventions(), 0);

    let (failed, c, cid) = submit("scan-detect", 3, json!({"failAfterGate": true}));
    cx.run_until_parked();
    assert_eq!(cx.active_idle_sleep_preventions(), 1);
    drop(failed);
    assert!(matches!(ending(&c).report, Report::Failed { .. }));
    assert!(supervisor.forget(cid));
    cx.run_until_parked();
    assert_eq!(cx.active_idle_sleep_preventions(), 0);

    cx.set_idle_sleep_prevention_delay(Duration::from_secs(60));
    let (_stop, d, did) = submit("ocr", 4, json!({"pages":{"pageCount": 2}}));
    cx.run_until_parked();
    assert!(supervisor.cancel(did));
    assert!(matches!(ending(&d).report, Report::Cancelled));
    assert!(supervisor.forget(did));
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(Duration::from_secs(60));
    assert_eq!(
        cx.active_idle_sleep_preventions(),
        0,
        "late acquisition cannot outlive a cancelled job"
    );

    cx.set_idle_sleep_prevention_delay(Duration::ZERO);
    cx.set_idle_sleep_prevention_fails(true);
    let (unavailable, e, eid) = submit("scan-convert", 5, json!({}));
    cx.run_until_parked();
    assert_eq!(cx.active_idle_sleep_preventions(), 0);
    drop(unavailable);
    assert!(
        matches!(ending(&e).report, Report::Completed { .. }),
        "power management is best-effort"
    );
    assert!(supervisor.forget(eid));
}

#[test]
fn queued_long_job_admits_on_supervisor_recheck_without_raster_pressure() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let fixture = Fixture::new("queued-recheck");
    let capacity = Arc::new(AtomicUsize::new(1));
    let supervisor = Supervisor::new_with_capacity_override_and_recheck_for_test(
        Config {
            engine: fixture.engine.clone(),
            root: fixture.root.clone(),
            max_running: 1,
            inactivity_timeout: DEFAULT_INACTIVITY_TIMEOUT,
        },
        capacity.clone(),
        Duration::from_millis(25),
    );

    let gate1_path = fixture.pid_file("gate-1");
    let gate1 = fs::File::create(&gate1_path).unwrap();
    gate1.lock().unwrap();
    let gate2_path = fixture.pid_file("gate-2");
    let gate2 = fs::File::create(&gate2_path).unwrap();
    gate2.lock().unwrap();

    // Job 1 starts immediately; with an empty queue the supervisor must NOT arm
    // any background admission recheck.
    let (tx1, rx1) = mpsc::channel();
    let mut job1 = spec(1, json!({"holdUntilReleased": gate1_path}), false);
    job1.job["kind"] = json!("images-to-pdf");
    let id1 = supervisor.submit(job1, tx1).unwrap();
    assert!(matches!(next(&rx1).report, Report::Started { .. }));
    assert!(!supervisor.admission_recheck_armed_for_test());
    assert_eq!(supervisor.admission_recheck_ticks_for_test(), 0);

    // Moderate pressure (e.g. 1.5 GiB free on 16 GiB host -> live cap 1, above
    // the 512 MiB raster-pressure threshold so no raster event occurs):
    // submitting a second long job queues it and arms the supervisor's recheck.
    let (tx2, rx2) = mpsc::channel();
    let mut job2 = spec(2, json!({"holdUntilReleased": gate2_path}), false);
    job2.job["kind"] = json!("images-to-pdf");
    let id2 = supervisor.submit(job2, tx2).unwrap();
    assert_eq!(supervisor.running(), 1);
    assert!(supervisor.admission_recheck_armed_for_test());
    assert!(
        supervisor
            .active_jobs()
            .iter()
            .any(|j| j.id == id2 && j.phase == Phase::Queued),
        "second long job must wait in queue while capacity is 1"
    );

    // Memory recovers -> capacity grows to 2 -> supervisor's own recheck starts
    // job 2 automatically without waiting for job 1 or any raster-pressure event.
    capacity.store(2, Ordering::SeqCst);
    assert!(matches!(next(&rx2).report, Report::Started { .. }));
    assert_eq!(supervisor.running(), 2);

    // Once the queue is empty, the recheck thread stops cleanly (zero idle polling).
    let deadline = Instant::now() + Duration::from_secs(2);
    while supervisor.admission_recheck_armed_for_test() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !supervisor.admission_recheck_armed_for_test(),
        "admission recheck must stop as soon as the queue empties"
    );
    assert!(supervisor.admission_recheck_ticks_for_test() >= 1);

    // Cancelling a waiting queued job must also disarm the recheck cleanly.
    capacity.store(1, Ordering::SeqCst);
    let (tx3, rx3) = mpsc::channel();
    let mut job3 = spec(3, json!({"holdUntilReleased": gate2_path}), false);
    job3.job["kind"] = json!("optimize");
    let id3 = supervisor.submit(job3, tx3).unwrap();
    assert!(supervisor.admission_recheck_armed_for_test());
    assert!(supervisor.cancel(id3));
    assert!(matches!(next(&rx3).report, Report::Cancelled));
    let cancel_deadline = Instant::now() + Duration::from_secs(2);
    while supervisor.admission_recheck_armed_for_test() && Instant::now() < cancel_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !supervisor.admission_recheck_armed_for_test(),
        "cancelling the last queued job must stop the admission recheck"
    );

    drop(gate1);
    drop(gate2);
    assert!(matches!(ending(&rx1).report, Report::Completed { .. }));
    assert!(matches!(ending(&rx2).report, Report::Completed { .. }));
    assert!(supervisor.forget(id1));
    assert!(supervisor.forget(id2));
    assert!(supervisor.forget(id3));
}

#[test]
fn drop_does_not_walk_two_thousand_records_on_the_caller() {
    let fixture = Fixture::new("drop-records");
    let output = Output::for_test(&fixture.root);
    let dir = output.path.parent().unwrap().to_owned();
    for i in 0..2000 {
        fs::write(dir.join(format!("record-{i}")), b"x").unwrap();
    }
    let (tx, rx) = mpsc::sync_channel(0);
    CLEANUP.send(Workspace::Barrier(tx)).unwrap();
    drop(output);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2001);
    rx.recv_timeout(Duration::from_secs(20)).unwrap();
    cleanup_done();
    assert!(!dir.exists());
}

#[test]
fn adoption_has_room_from_pruned_checkpoint_before_releasing_output() {
    let fixture = Fixture::new("parts");
    let supervisor = fixture.supervisor(1);
    let receipt = fixture.pid_file("blocks");
    let (tx, rx) = mpsc::channel();
    supervisor
        .submit(spec(1, json!({"output":true,"parts":receipt}), true), tx)
        .unwrap();
    let Report::Completed {
        output: Some(output),
        ..
    } = ending(&rx).report
    else {
        panic!("missing output")
    };
    assert!(fs::read_to_string(receipt).unwrap().parse::<u64>().unwrap() >= 16 * 1024 * 1024);
    let dir = output.path.parent().unwrap();
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    assert!(!dir.parent().unwrap().join("done-0").exists());
    supervisor.sweep();
    let adopted = fixture.root.join("adopted.pdf");
    fs::copy(&output.path, &adopted).unwrap();
    assert_eq!(fs::read(adopted).unwrap(), b"pages 1");
    drop(output);
    cleanup_done();
}

#[test]
fn dropping_the_last_preview_reference_does_not_walk_its_folder_on_the_caller() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let input = root.join("input.pdf");
    fs::write(
        &input,
        crate::output::tests::pdf_with_attachments_and_metadata(),
    )
    .unwrap();
    let source = crate::output::tests::local_source(&root, input);
    let preview = crate::output::PreviewSource::default();
    let (_, snapshot) = preview.read(source, &Stop::default()).unwrap();
    let path = snapshot.preview_path_for_test();
    drop(preview);
    let (tx, rx) = mpsc::sync_channel(0);
    CLEANUP.send(Workspace::Barrier(tx)).unwrap();
    drop(snapshot);
    let still_present = path.exists();
    rx.recv_timeout(Duration::from_secs(20)).unwrap();
    cleanup_done();
    assert!(still_present);
    assert!(!path.exists());
}

fn finished_run(fixture: &Fixture, profile: &Path) -> Output {
    let supervisor = fixture.supervisor(1);
    let (tx, rx) = mpsc::channel();
    let mut job = spec(1, json!({"output":true}), true);
    job.storage = Storage::Result(
        profile.to_owned(),
        json!({"id":format!("finished-{}",crate::store::fsio::random_uuid()),"basis":"revision-1"}),
    );
    supervisor.submit(job, tx).unwrap();
    let Report::Completed {
        output: Some(output),
        ..
    } = ending(&rx).report
    else {
        panic!("expected a finished result")
    };
    let dir = output.path.parent().unwrap().parent().unwrap();
    assert!(dir.join(checkpoint::waiting::WAITING).is_file());
    assert!(!dir.join("done-0").exists());
    output
}

#[test]
fn crash_recovery_distinguishes_finalizing_and_waiting() {
    const CHILD: &str = "EVB_TEST_FINISHED_PROFILE";
    if let Some(root) = env::var_os(CHILD) {
        let fixture = Fixture::new("finished-child");
        let profile = PathBuf::from(root);
        let output = finished_run(&fixture, &profile);
        fs::write(
            profile.join("path"),
            output.path.as_os_str().as_encoded_bytes(),
        )
        .unwrap();
        if env::var_os("EVB_TEST_VALIDATED").is_some() {
            output
                .validated(json!({"basis":"revision-1","pages":[1,2]}))
                .unwrap();
        }
        drop(fixture);
        std::process::exit(75);
    }
    for validated in [false, true] {
        let fixture = Fixture::new(&format!("finished-{validated}"));
        let profile = fixture.root.clone();
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "jobs::tests::crash_recovery_distinguishes_finalizing_and_waiting",
            ])
            .env(CHILD, &profile);
        if validated {
            command.env("EVB_TEST_VALIDATED", "yes");
        }
        let child = command.output().unwrap();
        assert_eq!(child.status.code(), Some(75), "{child:?}");
        let path = PathBuf::from(fs::read_to_string(profile.join("path")).unwrap());
        assert!(path.exists());
        // An older supervisor only knows its original two scratch namespaces.
        fixture.supervisor(1).sweep();
        let store = crate::store::Store::open(&profile.join("store")).unwrap();
        let mut entries = Output::recover(&profile, &store);
        assert_eq!(entries.len(), 1);
        let (dir, entry) = entries.pop().unwrap();
        let receipt = entry.unwrap();
        assert_eq!(receipt["basis"], "revision-1");
        assert_eq!(receipt["content"].is_string(), validated);
        assert_eq!(dir.join(receipt["file"].as_str().unwrap()), path);
        assert_eq!(fs::read(&path).unwrap(), b"pages 1");
        assert!(!dir.join("done-0").exists());
        assert_eq!(Output::recover(&profile, &store).len(), 1);
    }
}

#[test]
fn identical_results_survive_sweep_and_retire_independently() {
    let fixture = Fixture::new("waiting");
    let profile = &fixture.root;
    let first = finished_run(&fixture, profile);
    first.validated(json!({"basis":"a"})).unwrap();
    let original = first.path.clone();
    drop(first);
    cleanup_done();
    let store = DirCheckpoints::new(&profile.join("finished-v1"));
    assert_eq!(store.sweep(Duration::ZERO), 0);
    let second = finished_run(&fixture, profile);
    assert_ne!(second.path, original);
    second.validated(json!({"basis":"b"})).unwrap();
    drop(second);
    cleanup_done();
    let documents = crate::store::Store::open(&profile.join("store")).unwrap();
    let mut entries = Output::recover(profile, &documents);
    assert_eq!(entries.len(), 2);
    let (first, receipt) = entries.pop().unwrap();
    let (second, other) = entries.pop().unwrap();
    let receipt = receipt.unwrap();
    assert_ne!(receipt["id"], other.unwrap()["id"]);
    let path = first.join("job/output");
    fs::write(&path, b"pages 2").unwrap();
    assert!(!crate::store::witness::holds(&path, receipt["content"].as_str().unwrap()).unwrap());
    assert_eq!(Output::recover(profile, &documents).len(), 2);
    fs::write(first.join(checkpoint::waiting::WAITING), b"{").unwrap();
    fs::remove_file(second.join("job/output")).unwrap();
    let damaged = Output::recover(profile, &documents);
    assert_eq!(damaged.len(), 2);
    assert!(damaged.iter().all(|(_, result)| result.is_err()));
    assert_eq!(store.sweep(Duration::ZERO), 0);
}

#[test]
fn waiting_result_never_replaces_an_incomplete_document() {
    let fixture = Fixture::new("incomplete-adoption");
    let profile = &fixture.root;
    let output = finished_run(&fixture, profile);
    let path = output.path.clone();
    drop(output);
    cleanup_done();
    let store = crate::store::Store::open(&profile.join("store")).unwrap();
    let (_, entry) = Output::recover(profile, &store).pop().unwrap();
    let id = entry.unwrap()["id"].as_str().unwrap().to_owned();
    let dir = store
        .root()
        .join(crate::store::manifest::DOCUMENTS_DIR)
        .join(&id);
    fs::create_dir_all(&dir).unwrap();
    assert!(
        crate::pilot_edit::PilotEdit::generated_as(
            &store,
            profile.join("result.pdf"),
            &path,
            Some(id)
        )
        .is_err()
    );
    assert!(fs::read_dir(&dir).unwrap().next().is_none());
    assert!(Output::recover(profile, &store).pop().unwrap().1.is_err());
    assert!(path.is_file());
}

#[test]
fn damaged_adoption_does_not_consume_the_sound_result() {
    let f = Fixture::new("changed-adoption");
    let store = crate::store::Store::open(&f.root.join("store")).unwrap();
    let out = finished_run(&f, &f.root);
    out.validated(json!({})).unwrap();
    let (_, receipt) = Output::recover(&f.root, &store).pop().unwrap();
    let id = receipt.unwrap()["id"].as_str().unwrap().to_owned();
    let made = crate::pilot_edit::PilotEdit::generated_as(
        &store,
        f.root.join("made.pdf"),
        &out.path,
        Some(id),
    )
    .unwrap();
    let revision = made.working().unwrap().path.clone();
    let path = out.path.clone();
    drop((made, out));
    cleanup_done();
    fs::write(revision, b"pages 2").unwrap();
    for _ in 0..2 {
        let (dir, receipt) = Output::recover(&f.root, &store).pop().unwrap();
        assert!(
            checkpoint::waiting::act::<()>(&store, &dir, receipt.unwrap(), false, |_| panic!())
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), b"pages 1");
    }
}

#[test]
fn discard_after_retirement_needs_no_marker_write() {
    use crate::store::{Store, drill::testing};
    let f = Fixture::new("settled-discard");
    let store = Store::open(&f.root.join("store")).unwrap();
    let source = crate::pilot_edit::PilotEdit::new(f.root.join("source.pdf"), Some(store.clone()));
    let out = finished_run(&f, &f.root);
    let (_, receipt) = Output::recover(&f.root, &store).pop().unwrap();
    let id = receipt.unwrap()["id"].as_str().unwrap().to_owned();
    let made = source
        .adopt_scan(f.root.join("made.pdf"), &out, id.clone())
        .unwrap();
    let revision = made.working().unwrap().path.clone();
    testing::on("manifest-temp-written", || {
        Err(io::ErrorKind::StorageFull.into())
    });
    let discarded = made.retire(true);
    testing::clear();
    discarded.unwrap();
    assert!(!revision.exists());
    assert!(!store.root().join(format!(".{id}")).exists());
    assert!(Output::recover(&f.root, &store).is_empty());
}

#[test]
fn unavailable_results_are_distinct_from_an_empty_list() {
    let f = Fixture::new("unavailable-results");
    let store = crate::store::Store::open(&f.root.join("store")).unwrap();
    assert!(Output::recover(&f.root, &store).is_empty());
    fs::create_dir_all(&f.root).unwrap();
    fs::write(f.root.join("finished-v1"), b"blocked").unwrap();
    assert!(Output::recover(&f.root, &store).pop().unwrap().1.is_err());
}

#[test]
fn only_the_listed_result_can_be_opened_or_discarded() {
    use checkpoint::waiting::act;
    let f = Fixture::new("selected-result");
    let store = crate::store::Store::open(&f.root.join("store")).unwrap();
    let out = finished_run(&f, &f.root);
    out.validated(json!({})).unwrap();
    let (dir, r) = Output::recover(&f.root, &store).pop().unwrap();
    let r = r.unwrap();
    let discard = |r| act::<()>(&store, &dir, r, true, |_| panic!("discard opened a PDF"));
    assert!(discard(r.clone()).is_err(), "still owned by conversion");
    let path = out.path.clone();
    drop(out);
    cleanup_done();
    fs::write(&path, b"pages 2").unwrap();
    assert!(act::<()>(&store, &dir, r.clone(), false, |_| panic!("bad content")).is_err());
    fs::write(&path, b"pages 1").unwrap();
    assert!(
        act::<()>(&store, &dir, r.clone(), false, |_| Err(
            io::ErrorKind::StorageFull.into()
        ))
        .is_err()
    );
    assert_eq!(
        act(&store, &dir, r.clone(), false, |p| match p {
            checkpoint::waiting::Selected::Pdf(path) => fs::read(path),
            _ => panic!(),
        })
        .unwrap()
        .unwrap(),
        b"pages 1"
    );
    assert!(Output::recover(&f.root, &store).is_empty());
    drop(finished_run(&f, &f.root));
    cleanup_done();
    let (second, value) = Output::recover(&f.root, &store).pop().unwrap();
    assert_eq!(dir, second);
    assert!(discard(r).is_err());
    discard(value.unwrap()).unwrap();
    assert!(Output::recover(&f.root, &store).is_empty());
}

#[test]
fn quit_after_engine_exit_keeps_the_unopened_report() {
    let f = Fixture::new("quit-finished");
    let supervisor = f.supervisor(1);
    let (tx, rx) = mpsc::channel();
    let mut job = spec(1, json!({"output":true}), true);
    job.storage = Storage::Result(f.root.clone(), json!({"id":"finished-quit"}));
    supervisor.submit(job, tx).unwrap();
    let finished = ending(&rx);
    assert!(supervisor.stop_all(true, Instant::now()));
    drop(finished);
    cleanup_done();
    let store = crate::store::Store::open(&f.root.join("store")).unwrap();
    let mut results = Output::recover(&f.root, &store);
    assert_eq!(results.len(), 1);
    let (dir, r) = results.pop().unwrap();
    assert_eq!(
        fs::read(dir.join(r.unwrap()["file"].as_str().unwrap())).unwrap(),
        b"pages 1"
    );
}
