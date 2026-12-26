//! Model delivery against a loopback server: first use, interruption, damaged cache, cancellation,
//! retry, a refused write, offline restart and atomic activation (section 11.1 item 1).
use super::*;
use std::{
    io::{BufRead, BufReader},
    net::{TcpListener, TcpStream},
    sync::atomic::AtomicUsize,
};

/// A Tesseract-shaped file: two components, one present.
fn traineddata(seed: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&2u32.to_le_bytes());
    bytes.extend_from_slice(&20i64.to_le_bytes());
    bytes.extend_from_slice(&(-1i64).to_le_bytes());
    bytes.extend((0..4096).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)));
    bytes
}

fn digest(bytes: &[u8]) -> String {
    crate::store::witness::hex(&Sha256::digest(bytes))
}

/// What the server does with the n-th GET (from 0).
#[derive(Clone)]
enum Reply {
    Body(Vec<u8>),
    Status(u16),
    /// Sends this many bytes of the body, then stops sending without closing.
    Stall(Vec<u8>, usize),
    /// Sends this many bytes, then closes the connection.
    Drop(Vec<u8>, usize),
    /// Sends this many bytes of the body, pauses until released, then sends the rest.
    Hold(Vec<u8>, usize),
    /// Sends the body slowly: one chunk every 20 ms.
    Slow(Vec<u8>),
}

struct Server {
    url: String,
    gets: Arc<AtomicUsize>,
    heads: Arc<AtomicUsize>,
    stalled: Arc<AtomicUsize>,
    release: Arc<(Mutex<bool>, Condvar)>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let (lock, cv) = &*self.release;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }
}

fn serve(head_status: u16, replies: Vec<Reply>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/model.traineddata",
        listener.local_addr().unwrap()
    );
    let gets = Arc::new(AtomicUsize::new(0));
    let heads = Arc::new(AtomicUsize::new(0));
    let stalled = Arc::new(AtomicUsize::new(0));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let (g, h, s, r) = (
        gets.clone(),
        heads.clone(),
        stalled.clone(),
        release.clone(),
    );
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let (g, h, s, r, replies) =
                (g.clone(), h.clone(), s.clone(), r.clone(), replies.clone());
            thread::spawn(move || respond(stream, head_status, &replies, &g, &h, &s, &r));
        }
    });
    Server {
        url,
        gets,
        heads,
        stalled,
        release,
    }
}

fn respond(
    mut stream: TcpStream,
    head_status: u16,
    replies: &[Reply],
    gets: &AtomicUsize,
    heads: &AtomicUsize,
    stalled: &AtomicUsize,
    release: &(Mutex<bool>, Condvar),
) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let method = line.split(' ').next().unwrap_or("").to_owned();
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                break;
            }
        }
        if method == "HEAD" {
            heads.fetch_add(1, Ordering::SeqCst);
            let _ = write!(
                stream,
                "HTTP/1.1 {head_status} X\r\nContent-Length: 0\r\n\r\n"
            );
            continue;
        }
        let n = gets.fetch_add(1, Ordering::SeqCst);
        let reply = replies[n.min(replies.len() - 1)].clone();
        let head = |stream: &mut TcpStream, status: u16, len: usize| {
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
            );
        };
        match reply {
            Reply::Body(body) => {
                head(&mut stream, 200, body.len());
                let _ = stream.write_all(&body);
            }
            Reply::Status(status) => head(&mut stream, status, 0),
            Reply::Stall(body, at) => {
                struct StallGuard<'a>(&'a AtomicUsize);
                impl Drop for StallGuard<'_> {
                    fn drop(&mut self) {
                        self.0.fetch_sub(1, Ordering::SeqCst);
                    }
                }
                stalled.fetch_add(1, Ordering::SeqCst);
                let _guard = StallGuard(stalled);
                head(&mut stream, 200, body.len());
                let _ = stream.write_all(&body[..at]);
                let _ = stream.flush();
                let (lock, cv) = release;
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let _ = cv.wait_timeout_while(guard, Duration::from_secs(360), |done| !*done);
            }
            Reply::Drop(body, at) => {
                head(&mut stream, 200, body.len());
                let _ = stream.write_all(&body[..at]);
            }
            Reply::Hold(body, at) => {
                head(&mut stream, 200, body.len());
                let _ = stream.write_all(&body[..at]);
                let _ = stream.flush();
                let (lock, cv) = release;
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let _ = cv.wait_timeout_while(guard, Duration::from_secs(60), |done| !*done);
                let _ = stream.write_all(&body[at..]);
            }
            Reply::Slow(body) => {
                head(&mut stream, 200, body.len());
                for chunk in body.chunks(256) {
                    if stream.write_all(chunk).is_err() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
            }
        }
        return;
    }
}

fn unhurried() -> Timing {
    Timing {
        stall: Duration::from_secs(30),
        precheck: Duration::from_secs(30),
        // No wait between attempts: a waiter hears every retry however briefly it lasts.
        retry_delay: Duration::ZERO,
    }
}

fn models_with(dir: &Path, url: &str, bytes: &[u8], timing: Timing) -> Models {
    let pin = Pin {
        url: url.to_owned(),
        sha256: digest(bytes),
        bytes: bytes.len() as u64,
    };
    Models::with(
        dir.to_owned(),
        Box::new(move |code| registry::model(code).map(|_| pin.clone())),
        timing,
        3,
    )
}

fn models_with_clock(
    dir: &Path,
    url: &str,
    bytes: &[u8],
    timing: Timing,
    clock: Arc<TestClock>,
) -> Models {
    let pin = Pin {
        url: url.to_owned(),
        sha256: digest(bytes),
        bytes: bytes.len() as u64,
    };
    Models::with_clock(
        dir.to_owned(),
        Box::new(move |code| registry::model(code).map(|_| pin.clone())),
        timing,
        3,
        clock,
    )
}

fn models(dir: &Path, url: &str, bytes: &[u8]) -> Models {
    models_with(dir, url, bytes, unhurried())
}

fn ensure(models: &Models, code: &str) -> (Result<(), ModelError>, Vec<Progress>) {
    let mut heard = Vec::new();
    let result = models.ensure(&[code], &Cancel::default(), &mut |p| heard.push(p.clone()));
    (result, heard)
}

fn leftovers(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .filter(|name| name.contains(".download-"))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn first_use_downloads_and_an_offline_restart_reads_the_verified_model() {
    let dir = tempfile::tempdir().unwrap();
    let body = traineddata(1);
    let server = serve(200, vec![Reply::Body(body.clone())]);
    let store = models(dir.path(), &server.url, &body);
    assert_eq!(store.state("eng"), State::Missing);
    let (result, heard) = ensure(&store, "eng");
    assert_eq!(result, Ok(()));
    assert_eq!(fs::read(store.path("eng")).unwrap(), body);
    assert_eq!(heard.last().unwrap().received, body.len() as u64);
    assert_eq!(store.state("eng"), State::Installed);
    // A second run reads the verified file without the network.
    let offline = models(dir.path(), "http://127.0.0.1:9/none", &body);
    assert_eq!(offline.state("eng"), State::Installed);
    assert_eq!(ensure(&offline, "eng").0, Ok(()));
    assert_eq!(server.gets.load(Ordering::SeqCst), 1);
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn a_damaged_cache_downloads_again() {
    let dir = tempfile::tempdir().unwrap();
    let body = traineddata(2);
    let server = serve(200, vec![Reply::Body(body.clone())]);
    let store = models(dir.path(), &server.url, &body);
    let mut damaged = body.clone();
    damaged[2000] ^= 0xff;
    fs::write(store.path("eng"), &damaged).unwrap();
    assert_eq!(store.state("eng"), State::Missing);
    assert_eq!(ensure(&store, "eng").0, Ok(()));
    assert_eq!(fs::read(store.path("eng")).unwrap(), body);
}

#[test]
fn a_mismatched_download_never_replaces_the_previous_file() {
    let dir = tempfile::tempdir().unwrap();
    let pinned = traineddata(3);
    let wrong = traineddata(4);
    let previous = traineddata(5);
    let server = serve(200, vec![Reply::Body(wrong)]);
    let store = models(dir.path(), &server.url, &pinned);
    fs::write(store.path("eng"), &previous).unwrap();
    let (result, _) = ensure(&store, "eng");
    let error = result.unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.retryable),
        ("CHECKSUM_MISMATCH", false)
    );
    // Final: one attempt only, and the earlier file is untouched.
    assert_eq!(server.gets.load(Ordering::SeqCst), 1);
    assert_eq!(fs::read(store.path("eng")).unwrap(), previous);
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn a_body_longer_than_its_pin_stops_at_once_and_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let pinned = traineddata(7);
    let mut longer = pinned.clone();
    longer.resize(pinned.len() + (4 << 20), 0);
    // The rest never comes: only a download that stops by itself answers before the stall timeout.
    let sent = pinned.len() + 1;
    let server = serve(200, vec![Reply::Stall(longer, sent)]);
    let store = models(dir.path(), &server.url, &pinned);
    let (result, heard) = ensure(&store, "eng");
    let error = result.unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.retryable),
        ("CHECKSUM_MISMATCH", false)
    );
    assert!(
        heard.iter().all(|p| p.received <= pinned.len() as u64),
        "nothing past the pinned size is kept: {heard:?}"
    );
    assert_eq!(server.gets.load(Ordering::SeqCst), 1);
    assert!(!store.path("eng").exists());
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn a_transient_failure_and_an_interrupted_body_retry() {
    let dir = tempfile::tempdir().unwrap();
    let body = traineddata(6);
    let server = serve(
        200,
        vec![
            Reply::Status(503),
            Reply::Drop(body.clone(), 1000),
            Reply::Body(body.clone()),
        ],
    );
    let store = models(dir.path(), &server.url, &body);
    let (result, heard) = ensure(&store, "eng");
    assert_eq!(result, Ok(()));
    assert_eq!(server.gets.load(Ordering::SeqCst), 3);
    assert!(heard.iter().any(|p| p.retrying && p.attempt == 2));
    assert!(heard.iter().any(|p| p.retrying && p.attempt == 3));
    assert_eq!(fs::read(store.path("eng")).unwrap(), body);
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn a_stalled_body_times_out_after_three_attempts() {
    let dir = tempfile::tempdir().unwrap();
    let body = traineddata(7);
    let prefix = 100;
    let server = serve(200, vec![Reply::Stall(body.clone(), prefix)]);
    let clock = TestClock::new();
    let store = models_with_clock(
        dir.path(),
        &server.url,
        &body,
        Timing {
            stall: Duration::from_millis(200),
            precheck: Duration::from_secs(30),
            retry_delay: Duration::ZERO,
        },
        clock.clone(),
    );
    let (done_tx, done_rx) = mpsc::channel();
    let worker = {
        let store = store.clone();
        thread::spawn(move || {
            let result = ensure(&store, "eng").0;
            let _ = done_tx.send(result);
        })
    };

    for attempt in 1..=3usize {
        // Wait until this attempt has received its stalled prefix and entered the body stall poll.
        assert!(
            clock.wait_for(Duration::from_secs(30), |state| {
                server.gets.load(Ordering::SeqCst) >= attempt
                    && state.body_timeouts == attempt - 1
                    && state.stalled_bytes == prefix as u64
            }),
            "attempt {attempt} never polled after consuming the full stalled prefix"
        );
        // 199 ms is below the 200 ms stall clock: this attempt must stay alive.
        let almost = clock.advance(Duration::from_millis(199));
        assert!(
            clock.wait_for(Duration::from_secs(30), |state| {
                state.body_timeouts >= attempt || state.last_body_stall_at >= Some(almost)
            }),
            "attempt {attempt} stopped polling before 200 ms"
        );
        assert_eq!(
            clock.body_timeouts(),
            attempt - 1,
            "attempt {attempt} timed out before reaching the 200 ms stall"
        );
        assert_eq!(server.gets.load(Ordering::SeqCst), attempt);

        // +1 ms reaches the 200 ms stall: the next poll must time out instead of continuing to wait.
        let expired = clock.advance(Duration::from_millis(1));
        assert!(
            clock.wait_for(Duration::from_secs(30), |state| {
                state.body_timeouts >= attempt || state.last_body_stall_at >= Some(expired)
            }),
            "attempt {attempt} hung at the 200 ms stall boundary"
        );
        assert_eq!(
            clock.body_timeouts(),
            attempt,
            "attempt {attempt} stayed alive past the configured 200 ms stall"
        );
    }

    let error = done_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("three timed-out attempts must finish within watchdog")
        .unwrap_err();
    worker.join().unwrap();
    assert_eq!(
        (error.code.as_str(), error.retryable),
        ("DOWNLOAD_TIMEOUT", true)
    );
    assert_eq!(server.gets.load(Ordering::SeqCst), 3);
    assert!(!store.path("eng").exists());
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn a_final_status_stops_at_the_precheck() {
    let dir = tempfile::tempdir().unwrap();
    let body = traineddata(8);
    let server = serve(404, vec![Reply::Body(body.clone())]);
    let store = models(dir.path(), &server.url, &body);
    let error = ensure(&store, "eng").0.unwrap_err();
    assert_eq!((error.code.as_str(), error.retryable), ("HTTP_404", false));
    assert_eq!(server.heads.load(Ordering::SeqCst), 1);
    assert_eq!(server.gets.load(Ordering::SeqCst), 0);
}

#[test]
fn a_cancel_ends_the_download_and_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let body = traineddata(9);
    // The server holds for 360 s and the stall clock is 300 s (and frozen at 0 ms on TestClock),
    // so only cancellation can wake the caller or end the worker before the 30 s watchdog.
    let server = serve(200, vec![Reply::Stall(body.clone(), 256)]);
    let clock = TestClock::new();
    let store = models_with_clock(
        dir.path(),
        &server.url,
        &body,
        Timing {
            stall: Duration::from_secs(300),
            precheck: Duration::from_secs(30),
            retry_delay: Duration::from_secs(60),
        },
        clock.clone(),
    );
    let cancel = Cancel::default();
    let (progress_tx, progress_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let caller = {
        let store = store.clone();
        let cancel = cancel.clone();
        thread::spawn(move || {
            let mut notified = false;
            let result = store.ensure(&["eng"], &cancel, &mut |p| {
                if p.received > 0 && !notified {
                    notified = true;
                    let _ = progress_tx.send(());
                }
            });
            let _ = done_tx.send(result);
        })
    };

    // Wait until the partial file exists on disk and both loops are parked in their real polls.
    progress_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("progress should report the stalled prefix");
    assert_eq!(
        leftovers(dir.path()).len(),
        1,
        "stalled download must have an in-progress partial file before cancel"
    );
    assert!(
        clock.wait_for(Duration::from_secs(30), |state| {
            state.wait_polls > 0 && state.stalled_bytes > 0
        }),
        "caller and worker must enter their real poll loops before cancel"
    );
    assert_eq!(
        server.stalled.load(Ordering::SeqCst),
        1,
        "server response must remain stalled when cancel is issued"
    );
    cancel.cancel();

    let result = done_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("cancelled caller did not return within watchdog");
    caller.join().unwrap();
    assert!(result.unwrap_err().cancelled());
    // Step/order check outside the polled loops: `ensure` must detach the task before returning,
    // without waiting on the stalled HTTP response or retry delay.
    assert_ne!(
        store.state("eng"),
        State::Downloading,
        "cancelled ensure must detach the task before returning"
    );
    assert_eq!(
        server.stalled.load(Ordering::SeqCst),
        1,
        "cancelled caller must return while the stalled HTTP response is still open"
    );

    // Wait for the worker to release its concurrency permit and verify while holding the store
    // lock that the partial file was already deleted before the permit dropped (and without
    // waiting on the stalled HTTP response).
    let inner = store.shared.lock();
    let (inner, _) = store
        .shared
        .changed
        .wait_timeout_while(inner, Duration::from_secs(30), |inner| inner.active > 0)
        .unwrap_or_else(|poison| poison.into_inner());
    assert_eq!(inner.active, 0, "aborted worker did not settle");
    assert!(
        leftovers(dir.path()).is_empty(),
        "partial file must be removed before the worker releases its permit"
    );
    assert!(!store.path("eng").exists());
    assert_eq!(
        server.stalled.load(Ordering::SeqCst),
        1,
        "worker cleanup must finish while the stalled HTTP response is still open"
    );
    drop(inner);

    // Poll-loop checks: verify the wait_changed / recv_poll step sizes and post-cancel iterations.
    let (wait_while_cancelled, recv_while_aborted, max_wait_bound, max_recv_bound) =
        clock.snapshot();
    assert!(
        max_wait_bound <= Duration::from_millis(100),
        "caller wait_changed poll step {max_wait_bound:?} exceeds 100 ms"
    );
    assert!(
        max_recv_bound <= Duration::from_millis(100),
        "worker recv_poll step {max_recv_bound:?} exceeds 100 ms"
    );
    assert!(
        wait_while_cancelled <= 1,
        "caller kept polling wait_changed after cancel ({wait_while_cancelled})"
    );
    assert!(
        recv_while_aborted <= 1,
        "worker kept polling recv_poll after abort ({recv_while_aborted})"
    );
    assert_eq!(clock.body_timeouts(), 0);
    assert_eq!(server.gets.load(Ordering::SeqCst), 1);
    drop(server);
}

#[test]
fn unwinding_the_last_model_waiter_allows_a_fresh_download() {
    let dir = tempfile::tempdir().unwrap();
    let body = traineddata(9);
    let server = serve(
        200,
        vec![Reply::Stall(body.clone(), 256), Reply::Body(body.clone())],
    );
    let store = models(dir.path(), &server.url, &body);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        store.ensure(&["eng"], &Cancel::default(), &mut |progress| {
            if progress.received > 0 {
                panic!("model progress failed");
            }
        })
    }));
    assert!(result.is_err());
    assert!(store.shared.lock().tasks.is_empty());
    assert_eq!(ensure(&store, "eng").0, Ok(()));
    assert_eq!(server.gets.load(Ordering::SeqCst), 2);
}

#[test]
fn concurrent_callers_share_one_download() {
    let dir = tempfile::tempdir().unwrap();
    let body = traineddata(10);
    let server = serve(200, vec![Reply::Slow(body.clone())]);
    let store = models(dir.path(), &server.url, &body);
    let callers: Vec<_> = (0..3)
        .map(|_| {
            let store = store.clone();
            thread::spawn(move || ensure(&store, "eng").0)
        })
        .collect();
    for caller in callers {
        assert_eq!(caller.join().unwrap(), Ok(()));
    }
    assert_eq!(server.gets.load(Ordering::SeqCst), 1);
}

#[test]
fn sublanguages_download_with_their_model() {
    let dir = tempfile::tempdir().unwrap();
    let body = traineddata(11);
    let server = serve(200, vec![Reply::Body(body.clone())]);
    let store = models(dir.path(), &server.url, &body);
    assert_eq!(ensure(&store, "ell").0, Ok(()));
    assert!(store.path("ell").exists() && store.path("grc").exists());
}

#[cfg(unix)]
#[test]
fn a_refused_write_fails_without_a_partial_model() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("tessdata");
    fs::create_dir(&models_dir).unwrap();
    fs::set_permissions(&models_dir, fs::Permissions::from_mode(0o555)).unwrap();
    if File::create(models_dir.join("probe")).is_ok() {
        // A superuser writes anyway; the refusal cannot be staged here.
        return;
    }
    let body = traineddata(12);
    let server = serve(200, vec![Reply::Body(body.clone())]);
    let store = models(&models_dir, &server.url, &body);
    let error = ensure(&store, "eng").0.unwrap_err();
    fs::set_permissions(&models_dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(error.code, "DOWNLOAD_FAILED");
    assert!(fs::read_dir(&models_dir).unwrap().next().is_none());
}

#[test]
fn the_header_check_follows_validate_traineddata_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.traineddata");
    let check = |bytes: &[u8]| {
        fs::write(&path, bytes).unwrap();
        valid_traineddata(&path).expect("readable test fixture")
    };
    assert!(check(&traineddata(0)));
    assert!(!check(&[0; 2048]), "no components");
    let mut out_of_range = traineddata(0);
    out_of_range[4..12].copy_from_slice(&9_999_999i64.to_le_bytes());
    assert!(!check(&out_of_range));
    assert!(!check(&traineddata(0)[..900]), "too small");
}

#[test]
fn cancel_retry_never_joins_aborted_download_preserves_siblings_and_serializes_publish() {
    // 1. Last leave must serialize with join under the registry lock so an aborted task
    //    is never visible as joinable in `inner.tasks`.
    let dir = tempfile::tempdir().unwrap();
    let body = traineddata(21);
    let server = serve(
        200,
        vec![Reply::Slow(body.clone()), Reply::Body(body.clone())],
    );
    let store = models(dir.path(), &server.url, &body);
    let task1 = store.join("eng");
    {
        let inner = store.shared.lock();
        let store_bg = store.clone();
        let task1_bg = task1.clone();
        let leaver = thread::spawn(move || store_bg.shared.leave("eng", &task1_bg));
        // Give the leaver thread time to run: before the fix it latches `abort = true`
        // while `task1` is still registered in `inner.tasks`.
        thread::sleep(Duration::from_millis(40));
        let still_registered = inner
            .tasks
            .get("eng")
            .is_some_and(|current| Arc::ptr_eq(current, &task1));
        let abort_latched = lock(&task1).abort.load(Ordering::SeqCst);
        assert!(
            !(still_registered && abort_latched),
            "last leave must not latch abort while task is still joinable in registry"
        );
        drop(inner);
        leaver.join().unwrap();
    }
    // A fresh caller immediately after leave must start a new download and succeed.
    assert_eq!(ensure(&store, "eng").0, Ok(()));
    assert_eq!(fs::read(store.path("eng")).unwrap(), body);

    // 2. Surviving sibling completes undisturbed when another waiter cancels.
    let dir2 = tempfile::tempdir().unwrap();
    let body2 = traineddata(22);
    let server2 = serve(200, vec![Reply::Slow(body2.clone())]);
    let store2 = models(dir2.path(), &server2.url, &body2);
    // The sibling is registered before the other waiter can cancel.
    let sibling = store2.join("eng");
    let cancel = Cancel::default();
    let stopper = cancel.clone();
    let cancelled = store2.ensure(&["eng"], &cancel, &mut |p| {
        if p.received > 0 {
            stopper.cancel();
        }
    });
    assert!(cancelled.unwrap_err().cancelled());
    let survivor = store2.wait(&[("eng", sibling)], &Cancel::default(), &mut |_| {});
    assert_eq!(survivor, Ok(()));
    assert_eq!(fs::read(store2.path("eng")).unwrap(), body2);
    assert_eq!(server2.gets.load(Ordering::SeqCst), 1);

    // 3. Permit is held until old worker cleanup finishes (concurrency = 1):
    //    cancel first download and retry immediately; max active permits never exceeds 1.
    let dir3 = tempfile::tempdir().unwrap();
    let body3 = traineddata(23);
    let server3 = serve(
        200,
        vec![Reply::Slow(body3.clone()), Reply::Body(body3.clone())],
    );
    let pin3 = Pin {
        url: server3.url.clone(),
        sha256: digest(&body3),
        bytes: body3.len() as u64,
    };
    let store3 = Models::with(
        dir3.path().to_owned(),
        Box::new(move |code| registry::model(code).map(|_| pin3.clone())),
        unhurried(),
        1,
    );
    let cancel3 = Cancel::default();
    let stopper3 = cancel3.clone();
    let res3 = store3.ensure(&["eng"], &cancel3, &mut |p| {
        if p.received > 0 {
            stopper3.cancel();
        }
    });
    assert!(res3.unwrap_err().cancelled());
    // Retry immediately while old worker may still be winding down.
    let retry_store = store3.clone();
    let retry = thread::spawn(move || ensure(&retry_store, "eng").0);
    while !retry.is_finished() {
        assert!(
            store3.shared.lock().active <= 1,
            "active downloads must never exceed concurrency=1"
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(retry.join().unwrap(), Ok(()));
    assert_eq!(fs::read(store3.path("eng")).unwrap(), body3);
    assert!(leftovers(dir3.path()).is_empty());

    // 4. Overlapping publication to the same installed model stays serialized and valid.
    let dir4 = tempfile::tempdir().unwrap();
    let body4 = traineddata(24);
    let server4 = serve(200, vec![Reply::Body(body4.clone())]);
    let store4 = models(dir4.path(), &server4.url, &body4);
    let pin4 = (store4.shared.pin)("eng").unwrap();
    let publishers: Vec<_> = (0..4)
        .map(|_| {
            let shared = store4.shared.clone();
            let pin = pin4.clone();
            thread::spawn(move || {
                let abort = AtomicBool::new(false);
                shared.attempt("eng", &pin, &abort, &mut |_| {})
            })
        })
        .collect();
    for handle in publishers {
        assert_eq!(handle.join().unwrap(), Ok(()));
    }
    assert_eq!(fs::read(store4.path("eng")).unwrap(), body4);
    assert!(leftovers(dir4.path()).is_empty());
}

/// The real pins against evb-ocr-models: `cargo test -- --ignored pinned_models`.
#[test]
#[ignore = "downloads from the network"]
fn pinned_models_download_from_evb_ocr_models() {
    let dir = tempfile::tempdir().unwrap();
    let store = Models::new(dir.path().to_owned());
    let mut heard = 0;
    store
        .ensure(&["heb", "grc"], &Cancel::default(), &mut |_| heard += 1)
        .unwrap();
    assert!(heard > 0);
    assert_eq!(store.state("heb"), State::Installed);
    assert_eq!(store.state("grc"), State::Installed);
}

#[cfg(unix)]
#[test]
fn ocr_p10_unreadable_cache_is_reported_separately_from_missing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let body = traineddata(2);
    let server = serve(200, vec![Reply::Body(body.clone())]);
    let cache = dir.path().join("models");
    fs::create_dir(&cache).unwrap();
    let store = models(&cache, &server.url, &body);
    assert_eq!(store.state("eng"), State::Missing);
    fs::write(store.path("eng"), body).unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o0)).unwrap();
    let actual = store.state("eng");
    let inaccessible = fs::File::open(store.path("eng"))
        .is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied);
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
    if inaccessible {
        assert_eq!(
            actual,
            State::Unreadable,
            "a read denial is not a missing pack"
        );
    }
    assert_eq!(store.state("eng"), State::Installed);
    assert_eq!(server.gets.load(Ordering::SeqCst), 0);
}

#[cfg(unix)]
fn sample_run_phases() -> Vec<crate::ocr::run::Phase> {
    use crate::{
        jobs,
        ocr::{
            chooser::{Pages, Settings},
            run::{Event, Finish, Request},
        },
    };
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input.pdf");
    fs::write(&input, b"%PDF-1.4\n%%EOF\n").unwrap();
    let engine = root.path().join("fake-engine");
    crate::test_exec::write_script(
        &engine,
        r#"#!/usr/bin/env python3
import json, sys
r=json.load(sys.stdin)
opts=r["job"]["options"]
if opts.get("selectOnly"):
    report={"outcome":"selected","requestedPages":2,"optionalModels":["fra"]}
else:
    for value in [0,0,1,1,2,2]:
        print(json.dumps({"type":"progress","completed":value,"total":2}),flush=True)
    report={"outcome":"no-pages-to-process"}
print(json.dumps({"type":"result","result":{"kind":"ocr","report":report}}))
"#,
    );
    let body = traineddata(5);
    let server = serve(200, vec![Reply::Slow(body.clone())]);
    let store = models(&root.path().join("models"), &server.url, &body);
    let supervisor = jobs::Supervisor::new(jobs::Config {
        engine,
        root: root.path().join("jobs"),
        max_running: 1,
        inactivity_timeout: Duration::from_secs(30),
    });
    let request = Request {
        input,
        pages: Pages::All { count: 2 },
        settings: Settings::default(),
        owner: 7,
    };
    let (tx, rx) = mpsc::channel();
    let _handle = crate::ocr::run::start(request, store.clone(), supervisor, move |ev| {
        tx.send(ev).unwrap();
    })
    .unwrap();
    let mut phases = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            Event::Phase(phase) => phases.push(phase),
            Event::Finished(Finish::NothingToDo(_)) => break,
            Event::Finished(_) => panic!("unexpected simulated engine outcome"),
        }
    }
    assert_eq!(store.state("fra"), State::Installed);
    phases
}

#[cfg(unix)]
#[test]
fn ocr_p10_optional_download_reports_bytes_before_processing() {
    use crate::ocr::run::Phase;
    let phases = sample_run_phases();
    let start = phases
        .iter()
        .position(|p| matches!(p, Phase::Processing { .. }))
        .unwrap();
    assert!(phases[..start].iter().any(|p|matches!(p,Phase::Models(Some(progress)) if progress.model=="fra" && progress.received>0)), "a completed optional download must notify the reader about received bytes");
}

#[test]
fn ocr_p10_review_directory_at_model_path_stays_unreadable_after_failed_install() {
    let dir = tempfile::tempdir().unwrap();
    let body = traineddata(2);
    let server = serve(200, vec![Reply::Body(body.clone())]);
    let store = models(dir.path(), &server.url, &body);
    let path = store.path("eng");
    assert_eq!(store.state("eng"), State::Missing);
    fs::create_dir(&path).unwrap();
    assert_eq!(store.state("eng"), State::Unreadable);
    assert_eq!(ensure(&store, "eng").0.unwrap_err().code, "DOWNLOAD_FAILED");
    let attempted = server.gets.load(Ordering::SeqCst);
    assert!(attempted > 0);
    assert!(path.is_dir());
    fs::remove_dir(&path).unwrap();
    assert!(ensure(&store, "eng").0.is_ok());
    assert_eq!(store.state("eng"), State::Installed);
    assert_eq!(server.gets.load(Ordering::SeqCst), attempted + 1);
}

#[cfg(unix)]
#[test]
fn ocr_p10_repair_unreadable_model_before_ocr_processing() {
    use crate::{
        jobs,
        ocr::{
            chooser::{Pages, Settings},
            run::{Event, Finish, Request},
        },
    };
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let body = traineddata(42);
    let server = serve(200, vec![Reply::Body(body.clone())]);
    let cache = root.path().join("models");
    fs::create_dir(&cache).unwrap();
    let store = models(&cache, &server.url, &body);
    fs::write(store.path("eng"), traineddata(13)).unwrap();
    fs::set_permissions(store.path("eng"), fs::Permissions::from_mode(0o0)).unwrap();
    if fs::File::open(store.path("eng")).is_ok() {
        // A superuser cannot stage the unreadable file; the damaged-cache test covers that case.
        return;
    }
    assert_eq!(store.state("eng"), State::Unreadable);

    let input = root.path().join("input.pdf");
    fs::write(&input, b"%PDF-1.4\n%%EOF\n").unwrap();
    let engine = root.path().join("fake-engine");
    let source = format!(
        r#"#!/usr/bin/env python3
import hashlib, json, sys
r=json.load(sys.stdin)
opts=r["job"]["options"]
if opts.get("selectOnly"):
    report={{"outcome":"selected","requestedPages":1,"neededModels":["eng"]}}
else:
    assert opts["models"] == ["eng"]
    assert hashlib.sha256(open(r["inputs"][1],"rb").read()).hexdigest() == "{}"
    report={{"outcome":"no-pages-to-process"}}
print(json.dumps({{"type":"result","result":{{"kind":"ocr","report":report}}}}))
"#,
        digest(&body)
    );
    crate::test_exec::write_script(&engine, &source);
    let supervisor = jobs::Supervisor::new(jobs::Config {
        engine,
        root: root.path().join("jobs"),
        max_running: 1,
        inactivity_timeout: Duration::from_secs(30),
    });
    let request = Request {
        input,
        pages: Pages::All { count: 1 },
        settings: Settings::default(),
        owner: 7,
    };
    let (tx, rx) = mpsc::channel();
    let _handle = crate::ocr::run::start(request, store.clone(), supervisor, move |ev| {
        tx.send(ev).unwrap();
    })
    .unwrap();
    loop {
        match rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            Event::Phase(_) => {}
            Event::Finished(Finish::NothingToDo(_)) => break,
            Event::Finished(Finish::Failed { code, .. }) => {
                panic!("model repair blocked OCR: {code}")
            }
            Event::Finished(_) => panic!("unexpected simulated engine outcome"),
        }
    }
    assert_eq!(server.gets.load(Ordering::SeqCst), 1);
    assert_eq!(store.state("eng"), State::Installed);
    assert_eq!(fs::read(store.path("eng")).unwrap(), body);
    assert!(leftovers(&cache).is_empty());
}

#[test]
fn ocr_p10_repair_reports_actual_failed_install_without_displacing_directory() {
    let dir = tempfile::tempdir().unwrap();
    let body = traineddata(2);
    let server = serve(200, vec![Reply::Body(body.clone())]);
    let store = models(dir.path(), &server.url, &body);
    let path = store.path("eng");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("keep"), b"do not displace").unwrap();
    assert_eq!(store.state("eng"), State::Unreadable);
    let failure = ensure(&store, "eng").0.unwrap_err();
    assert_eq!(failure.code, "DOWNLOAD_FAILED");
    assert!(
        server.gets.load(Ordering::SeqCst) > 0,
        "the repair must actually be attempted"
    );
    assert_eq!(fs::read(path.join("keep")).unwrap(), b"do not displace");
    assert!(leftovers(dir.path()).is_empty());
    fs::remove_file(path.join("keep")).unwrap();
    fs::remove_dir(&path).unwrap();
    assert!(ensure(&store, "eng").0.is_ok());
    assert_eq!(store.state("eng"), State::Installed);
}

/// Runs with the real pinned English model and a generated raster PDF reading
/// "ANNUAL ARCHIVE / THIRTY PRINTED MAPS". The transfer is still loopback-only.
#[cfg(unix)]
#[test]
#[ignore = "requires EVB_OCR_REPAIR_ENGINE, EVB_OCR_REPAIR_MODEL and EVB_OCR_REPAIR_INPUT"]
fn ocr_p10_repair_real_pinned_model_and_recognize_generated_pdf() {
    use std::{
        env,
        os::unix::fs::PermissionsExt,
        process::{Command, Stdio},
    };

    let root = tempfile::tempdir().unwrap();
    let pinned = registry::model("eng").unwrap();
    let body = fs::read(env::var_os("EVB_OCR_REPAIR_MODEL").unwrap()).unwrap();
    assert_eq!(digest(&body), pinned.sha256);
    assert_eq!(body.len() as u64, pinned.bytes);
    let server = serve(200, vec![Reply::Body(body.clone())]);
    let cache = root.path().join("models");
    fs::create_dir(&cache).unwrap();
    let store = models(&cache, &server.url, &body);
    let path = store.path("eng");
    fs::write(&path, &body).unwrap();

    // Temporary denial resolves before the job starts: keep the valid file, no download.
    fs::set_permissions(&path, fs::Permissions::from_mode(0o0)).unwrap();
    assert!(File::open(&path).is_err(), "run this control unprivileged");
    assert_eq!(store.state("eng"), State::Unreadable);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(ensure(&store, "eng").0, Ok(()));
    assert_eq!(server.gets.load(Ordering::SeqCst), 0);

    // A persistent read denial can be repaired by replacing the cache path, not changing
    // the original file's permissions. The transfer must verify against the pinned hash.
    fs::write(&path, b"bad model").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o0)).unwrap();
    assert_eq!(store.state("eng"), State::Unreadable);
    let (outcome, progress) = ensure(&store, "eng");
    assert_eq!(outcome, Ok(()));
    assert_eq!(progress.last().unwrap().received, pinned.bytes);
    assert_eq!(server.gets.load(Ordering::SeqCst), 1);
    assert_eq!(store.state("eng"), State::Installed);
    assert_eq!(digest(&fs::read(&path).unwrap()), pinned.sha256);

    let input = PathBuf::from(env::var_os("EVB_OCR_REPAIR_INPUT").unwrap());
    let scratch = root.path().join("scratch");
    fs::create_dir(&scratch).unwrap();
    let request = serde_json::json!({
        "inputs": [input, path], "scratch": scratch, "cores": 1, "memoryMb": 512,
        "job": {"kind": "ocr", "options": {
            "pages": {"kind": "all", "pageCount": 1, "languages": ["eng"]},
            "models": ["eng"], "qualityProfile": "balanced",
            "preprocessingMode": "off", "supersessionPolicy": "missing-only"
        }}
    });
    let mut child = Command::new(env::var_os("EVB_OCR_REPAIR_ENGINE").unwrap())
        .arg("run")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{request}\n").as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let reply = String::from_utf8(output.stdout).unwrap();
    let result = reply
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|event| event["type"] == "result")
        .unwrap();
    assert_eq!(result["result"]["report"]["outcome"], "written");
    let pdf = scratch.join(result["result"]["output"].as_str().unwrap());
    let text = Command::new("pdftotext")
        .arg(pdf)
        .arg("-")
        .output()
        .unwrap();
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.contains("ANNUAL ARCHIVE") && text.contains("THIRTY PRINTED MAPS"),
        "{text}"
    );
}

#[test]
fn startup_sweep_removes_leftover_partial_downloads_without_touching_valid_or_unrelated_entries() {
    let dir = tempfile::tempdir().unwrap();
    let tessdata = dir.path().join("tessdata");
    fs::create_dir(&tessdata).unwrap();

    // Missing directory is a quiet no-op.
    sweep_stale_downloads(&dir.path().join("missing-tessdata"));

    // Known-model partial downloads (including multi-part codes) are removed.
    let stale_eng = tessdata.join("eng.traineddata.download-0123456789abcdef");
    let stale_ita_old = tessdata.join("ita_old.traineddata.download-fedcba9876543210");
    fs::write(&stale_eng, b"partial-1").unwrap();
    fs::write(&stale_ita_old, b"partial-2").unwrap();

    // Installed models, unknown codes, malformed suffixes, import temps, and directories stay.
    let installed = tessdata.join("eng.traineddata");
    let unknown_code = tessdata.join("custom.traineddata.download-0123456789abcdef");
    let short_hex = tessdata.join("eng.traineddata.download-01234567");
    let uppercase_hex = tessdata.join("eng.traineddata.download-FEDCBA9876543210");
    let non_hex = tessdata.join("eng.traineddata.download-0123456789abcdeg");
    let import_tmp = tessdata.join("eng.traineddata.import.tmp");
    let dir_entry = tessdata.join("fra.traineddata.download-0123456789abcdef");
    fs::write(&installed, b"installed").unwrap();
    fs::write(&unknown_code, b"unknown").unwrap();
    fs::write(&short_hex, b"short").unwrap();
    fs::write(&uppercase_hex, b"upper").unwrap();
    fs::write(&non_hex, b"nonhex").unwrap();
    fs::write(&import_tmp, b"import").unwrap();
    fs::create_dir(&dir_entry).unwrap();

    #[cfg(unix)]
    let (symlink_entry, symlink_target, symlink_root, symlink_root_stale) = {
        use std::os::unix::fs::symlink;
        let target = dir.path().join("outside-file");
        fs::write(&target, b"outside").unwrap();
        let entry = tessdata.join("deu.traineddata.download-0123456789abcdef");
        symlink(&target, &entry).unwrap();

        let real_root = dir.path().join("real-root");
        fs::create_dir(&real_root).unwrap();
        let root_stale = real_root.join("eng.traineddata.download-0123456789abcdef");
        fs::write(&root_stale, b"behind-symlink").unwrap();
        let link_root = dir.path().join("linked-tessdata");
        symlink(&real_root, &link_root).unwrap();
        (entry, target, link_root, root_stale)
    };

    sweep_stale_downloads(&tessdata);

    assert!(!stale_eng.exists());
    assert!(!stale_ita_old.exists());
    assert!(installed.exists());
    assert!(unknown_code.exists());
    assert!(short_hex.exists());
    assert!(uppercase_hex.exists());
    assert!(non_hex.exists());
    assert!(import_tmp.exists());
    assert!(dir_entry.is_dir());

    #[cfg(unix)]
    {
        assert!(fs::symlink_metadata(&symlink_entry).is_ok());
        assert!(symlink_target.exists());
        sweep_stale_downloads(&symlink_root);
        assert!(
            symlink_root_stale.exists(),
            "sweep must not follow a symlinked tessdata directory"
        );
    }
}

#[test]
fn startup_sweep_preserves_in_flight_download_temp_while_removing_stale_siblings() {
    let dir = tempfile::tempdir().unwrap();
    let tessdata = dir.path().join("tessdata");
    fs::create_dir(&tessdata).unwrap();

    let stale = tessdata.join("fra.traineddata.download-aaaaaaaaaaaaaaaa");
    fs::write(&stale, b"abandoned").unwrap();

    let body = traineddata(33);
    let server = serve(200, vec![Reply::Hold(body.clone(), 1024)]);
    let store = models(&tessdata, &server.url, &body);

    let sweep_dir = tessdata.clone();
    let release = server.release.clone();
    let mut swept = false;
    let outcome = store.ensure(&["eng"], &Cancel::default(), &mut |progress| {
        if !swept && progress.received > 0 {
            swept = true;
            // Confirm the active temp exists on disk, then run startup sweep concurrently.
            let active_temps: Vec<_> = leftovers(&sweep_dir)
                .into_iter()
                .filter(|name| name.starts_with("eng.traineddata.download-"))
                .collect();
            assert_eq!(active_temps.len(), 1);
            sweep_stale_downloads(&sweep_dir);
            assert!(
                !stale.exists(),
                "stale sibling download temp must be removed"
            );
            assert!(
                sweep_dir.join(&active_temps[0]).exists(),
                "in-flight download temp must not be removed by startup sweep"
            );
            let (lock, cv) = &*release;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cv.notify_all();
        }
    });

    assert!(
        swept,
        "progress callback must have observed the active download"
    );
    assert_eq!(outcome, Ok(()));
    assert_eq!(fs::read(store.path("eng")).unwrap(), body);
    assert!(leftovers(&tessdata).is_empty());
}

#[test]
fn disk_write_full_maps_to_non_retryable_disk_full_not_download_failed() {
    let full = disk_error("eng", &io::Error::from(io::ErrorKind::StorageFull));
    assert_eq!((full.code.as_str(), full.retryable), ("DISK_FULL", false));
    let quota = disk_error("eng", &io::Error::from(io::ErrorKind::QuotaExceeded));
    assert_eq!((quota.code.as_str(), quota.retryable), ("DISK_FULL", false));
    let denied = disk_error("eng", &io::Error::from(io::ErrorKind::PermissionDenied));
    assert_eq!(
        (denied.code.as_str(), denied.retryable),
        ("DOWNLOAD_FAILED", true)
    );
}

#[test]
fn model_download_creates_missing_folder_and_relies_on_os_write_not_precheck_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("nested").join("tessdata");
    let body = traineddata(43);
    let server = serve(200, vec![Reply::Body(body.clone())]);
    let store = models(&models_dir, &server.url, &body);

    assert_eq!(ensure(&store, "eng").0, Ok(()));
    assert_eq!(server.gets.load(Ordering::SeqCst), 1);
    assert_eq!(fs::read(store.path("eng")).unwrap(), body);
    assert!(leftovers(&models_dir).is_empty());
}
