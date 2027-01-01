//! The app's side of the handoff, and the line protocol on the helper's
//! stdin and stdout.
//!
//! Helper stdout, one JSON object per line: `{"event":"ready",…}` once it holds
//! the staging lock and everything verified, or `{"event":"refused",…}`; then
//! `{"event":"finished","outcome":…}`. App to helper stdin: `commit` or `commit-background` after
//! preservation, right before the app exits, or `cancel`. End of input
//! without `commit` (the app crashed or dropped the handle) cancels.

use std::ffi::c_int;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::install::{Launcher, Outcome, Recheck, Session, Timeouts, recover, recover_move};
use super::journal::{Journal, Phase};
use super::signature::MacVerifier;
use super::swap::write_durable;
use super::{Error, HANDOFF_FILE, HANDOFF_SCHEMA, HELPER_EXECUTABLE, Reason};
use crate::{Channel, Identity, PublisherPolicy, Refusal};

/// Starts the helper for the move from EVB Viewer Next to EVB Viewer.
pub const MOVE_FLAG: &str = "--move";
const MAX_HANDOFF_BYTES: u64 = 64 * 1024;

/// Named after the app, so EVB Viewer and EVB Viewer Next never share it.
pub(super) fn staging_name(identity: Identity) -> String {
    format!("{}.update", identity.bundle_id())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HandoffChannel {
    Stable,
    Nightly,
}

impl From<HandoffChannel> for Channel {
    fn from(channel: HandoffChannel) -> Self {
        match channel {
            HandoffChannel::Stable => Self::Stable,
            HandoffChannel::Nightly => Self::Nightly,
        }
    }
}

/// What the app writes beside the helper. It carries no trust settings:
/// unknown fields are refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandoffManifest {
    pub schema: u32,
    /// The installed bundle, `…/EVB Viewer Next.app`.
    pub target: PathBuf,
    /// The staged release version, without the leading `v`.
    pub version: String,
    pub channel: HandoffChannel,
    pub cohort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_nightly: Option<bool>,
    /// The running app, if it is not the one at `target`. That one can be older.
    #[serde(default)]
    pub app: Option<u32>,
}

impl HandoffManifest {
    pub fn new(
        target: PathBuf,
        version: String,
        request: crate::CheckRequest<'_>,
        app: Option<u32>,
    ) -> Self {
        Self {
            schema: HANDOFF_SCHEMA,
            target,
            version,
            channel: match request.channel {
                Channel::Stable => HandoffChannel::Stable,
                Channel::Nightly => HandoffChannel::Nightly,
            },
            native_nightly: request.handoff_nightly(),
            cohort: request.cohort.map(str::to_owned),
            app,
        }
    }

    pub fn load(dir: &Path) -> Result<Self, Error> {
        let path = dir.join(HANDOFF_FILE);
        let metadata =
            fs::symlink_metadata(&path).map_err(|error| Error::io("reading the handoff", error))?;
        if !metadata.is_file() || metadata.len() > MAX_HANDOFF_BYTES {
            return Err(Error::new(
                Reason::Invalid,
                "the handoff is not a small regular file",
            ));
        }
        let bytes = fs::read(&path).map_err(|error| Error::io("reading the handoff", error))?;
        let manifest: Self = serde_json::from_slice(&bytes)
            .map_err(|error| Error::new(Reason::Invalid, format!("handoff: {error}")))?;
        if manifest.schema != HANDOFF_SCHEMA || !manifest.target.is_absolute() {
            return Err(Error::new(
                Reason::Invalid,
                "handoff schema or target is invalid",
            ));
        }
        Ok(manifest)
    }

    fn store(&self, dir: &Path) -> Result<(), Error> {
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|error| Error::new(Reason::Io, error.to_string()))?;
        write_durable(&dir.join(HANDOFF_FILE), &bytes)
            .map_err(|error| Error::io("writing the handoff", error))
    }
}

/// Where the selector stages updates for `installed`: on the same volume, so
/// the swap is one atomic rename. `~/Library/Caches/<bundle ID>.update`
/// normally, `<parent>/.<bundle ID>.update` for an app on another volume.
pub fn staging_dir(installed: &Path) -> io::Result<PathBuf> {
    staging_beside(installed, &staging_name(Identity::THIS_BUILD))
}

pub(super) fn staging_beside(installed: &Path, name: &str) -> io::Result<PathBuf> {
    let parent = installed
        .parent()
        .ok_or_else(|| io::Error::other("the app bundle has no parent"))?;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute());
    let caches = home.map(|home| home.join("Library/Caches"));
    // The folder of a first installation may not be there yet.
    let device = |path: &Path| {
        let there = path.ancestors().find(|path| path.exists()).unwrap_or(path);
        fs::metadata(there).map(|metadata| metadata.dev())
    };
    match caches {
        Some(caches) if device(&caches).ok() == Some(device(parent)?) => Ok(caches.join(name)),
        _ => Ok(parent.join(format!(".{name}"))),
    }
}

/// Copies the helper out of the running app into `dir`, verifies the copy's
/// signature and writes the handoff. Returns the helper's path. The target is
/// that app itself or, if the handoff names its process, the user's own copy.
pub fn prepare_helper(
    dir: &Path,
    manifest: &HandoffManifest,
    verifier: &MacVerifier,
    policy: &PublisherPolicy,
) -> Result<PathBuf, Error> {
    if manifest.schema != HANDOFF_SCHEMA
        || (manifest.app.is_none() && manifest.target != verifier.installed())
    {
        return Err(Error::new(
            Reason::Invalid,
            "the handoff does not name the verified installation",
        ));
    }
    place_helper(dir, manifest, verifier, policy)
}

/// As [`prepare_helper`] for the move: `next` with `policy` is the app that
/// brings the helper, and the handoff names the one that is replaced.
pub(super) fn place_helper(
    dir: &Path,
    manifest: &HandoffManifest,
    next: &MacVerifier,
    policy: &PublisherPolicy,
) -> Result<PathBuf, Error> {
    let trust = next.trust(policy)?;
    let source = next
        .installed()
        .join("Contents/MacOS")
        .join(HELPER_EXECUTABLE);
    let partial = dir.join(format!("{HELPER_EXECUTABLE}.partial"));
    let _ = fs::remove_file(&partial);
    fs::copy(&source, &partial).map_err(|error| Error::io("copying the update helper", error))?;
    if let Err(error) = next.verify_helper(&partial, trust) {
        let _ = fs::remove_file(&partial);
        return Err(error);
    }
    let helper = dir.join(HELPER_EXECUTABLE);
    fs::rename(&partial, &helper).map_err(|error| Error::io("placing the update helper", error))?;
    manifest.store(dir)?;
    Ok(helper)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
enum Event {
    Ready { version: String },
    Refused { reason: Reason, detail: String },
    Finished { outcome: Outcome },
}

impl Event {
    /// Best effort: after `commit` the app may already be gone.
    fn emit(&self, out: &mut impl Write) {
        if let Ok(line) = serde_json::to_string(self) {
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Commit(bool),
    Cancel,
}

/// Reads the app's decision. Only an explicit commit proceeds.
fn read_decision(input: &mut impl BufRead) -> Decision {
    let mut line = String::new();
    match input.read_line(&mut line) {
        Ok(_) if line == "commit\n" => Decision::Commit(false),
        Ok(_) if line == "commit-background\n" => Decision::Commit(true),
        _ => Decision::Cancel,
    }
}

/// Everything the helper binary decides at build time.
pub struct HelperConfig<'a> {
    /// The selector's pinned policy, or why this build has none.
    pub policy: Result<PublisherPolicy, Refusal>,
    /// The policy of the app the helper belongs to. It is another one than
    /// `policy` only when EVB Viewer Next installs EVB Viewer.
    pub own: Result<PublisherPolicy, Refusal>,
    pub recheck: &'a dyn Recheck,
    pub make_verifier: fn(PathBuf) -> MacVerifier,
    pub launcher: &'a dyn Launcher,
    pub timeouts: Timeouts,
}

/// The helper's whole run in `dir`, where `helper` (the running executable)
/// lives. Returns the process exit code: 1 refused before ready, otherwise
/// [`Outcome::exit_code`].
pub fn run_handoff(
    dir: &Path,
    helper: &Path,
    config: &HelperConfig<'_>,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> u8 {
    let policies = config
        .policy
        .as_ref()
        .and_then(|policy| Ok((policy, config.own.as_ref()?)))
        .map_err(Error::from_refusal);
    let opened = policies.and_then(|(policy, own)| {
        Session::open(
            dir,
            helper,
            policy,
            own,
            config.recheck,
            config.make_verifier,
        )
    });
    let session = match opened {
        Ok(session) => session,
        Err(error) => {
            Event::Refused {
                reason: error.reason,
                detail: error.detail,
            }
            .emit(output);
            return 1;
        }
    };
    Event::Ready {
        version: session.journal().new_version.clone(),
    }
    .emit(output);
    let outcome = match read_decision(input) {
        Decision::Commit(background) => session.apply(config.launcher, config.timeouts, background),
        Decision::Cancel => session.cancel(),
    };
    Event::Finished {
        outcome: outcome.clone(),
    }
    .emit(output);
    outcome.exit_code()
}

/// How long the helper may take to check and unpack an update. It ends its own
/// tools and downloads before that, so only a helper that is stuck needs this.
const READY: Duration = Duration::from_secs(15 * 60);
/// How long it may take to put everything back after `cancel`.
const CANCELLED: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(50);

/// A started helper, from the app's side. Until [`Self::commit`] it has changed
/// nothing outside the staging directory, so it is ended with this handle. After
/// that nothing here ends it: only the helper and its journal know how far it is.
pub struct HelperHandle {
    child: Child,
    stdin: Option<ChildStdin>,
    /// Read on a thread, so that a helper that says nothing cannot hold the app.
    lines: Receiver<io::Result<String>>,
    dir: PathBuf,
    moves: bool,
    committed: bool,
}

/// Starts `dir/evb-update-helper --handoff` in its own process group, so a
/// signal to the app's group does not reach it.
pub fn spawn_helper(dir: &Path) -> Result<HelperHandle, Error> {
    spawn_with(dir, "--handoff")
}

/// `flag` is [`MOVE_FLAG`] when the helper of EVB Viewer Next installs EVB Viewer.
pub(super) fn spawn_with(dir: &Path, flag: &str) -> Result<HelperHandle, Error> {
    let mut child = Command::new(dir.join(HELPER_EXECUTABLE))
        .arg(flag)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|error| Error::io("starting the update helper", error))?;
    let stdin = child.stdin.take();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::new(Reason::Io, "no helper stdout"))?;
    let (said, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if said.send(line).is_err() {
                break;
            }
        }
    });
    Ok(HelperHandle {
        child,
        stdin,
        lines,
        dir: dir.to_owned(),
        moves: flag == MOVE_FLAG,
        committed: false,
    })
}

impl HelperHandle {
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    fn next_event(&mut self, limit: Duration, go_on: &dyn Fn() -> bool) -> Result<Event, Error> {
        let start = Instant::now();
        let mut gone = false;
        let line = loop {
            match self.lines.recv_timeout(POLL) {
                Ok(line) => {
                    break line.map_err(|error| Error::io("reading the update helper", error))?;
                }
                // Something it started can keep its output open after it ended.
                Err(_) if gone => {
                    return Err(Error::new(Reason::Io, "the update helper exited early"));
                }
                Err(RecvTimeoutError::Disconnected) => std::thread::sleep(POLL),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if !go_on() {
                return Err(Error::new(Reason::Cancelled, "the update was cancelled"));
            }
            if start.elapsed() >= limit {
                return Err(Error::new(
                    Reason::Io,
                    format!("the update helper did not answer within {limit:?}"),
                ));
            }
            gone = self.ended();
        };
        serde_json::from_str(&line).map_err(|error| {
            Error::new(
                Reason::Invalid,
                format!("update helper said {line:?}: {error}"),
            )
        })
    }

    /// Blocks until the helper holds the staging lock and verified the update
    /// against the installed app, or refused. Returns the version it will
    /// install. `go_on` is asked all the time, and `false` ends the helper.
    pub fn wait_ready(&mut self, go_on: &dyn Fn() -> bool) -> Result<String, Error> {
        self.ready_within(READY, go_on)
    }

    fn ready_within(&mut self, limit: Duration, go_on: &dyn Fn() -> bool) -> Result<String, Error> {
        let error = match self.next_event(limit, go_on) {
            Ok(Event::Ready { version }) => return Ok(version),
            Ok(Event::Refused { reason, detail }) => Error::new(reason, detail),
            Ok(Event::Finished { outcome }) => Error::new(
                Reason::Invalid,
                format!("finished before ready: {outcome:?}"),
            ),
            Err(error) => error,
        };
        self.end();
        Err(error)
    }

    /// Ends a helper that was not told to go on, with the tools it started, so
    /// that nothing uses the staging directory any more.
    fn end(&mut self) {
        if self.committed {
            return;
        }
        if !self.ended() {
            end_group(self.child.id());
            let _ = self.child.wait();
        }
        // It can have reserved the new app already, as in a cut.
        if let Ok(Some(journal)) = Journal::load(&self.dir)
            && journal.phase == Phase::Verified
        {
            let _ = if self.moves {
                recover_move(&self.dir)
            } else {
                recover(&self.dir)
            };
        }
    }

    fn send(&mut self, line: &str) -> Result<(), Error> {
        let mut stdin = self
            .stdin
            .take()
            .ok_or_else(|| Error::new(Reason::Invalid, "the decision was already sent"))?;
        writeln!(stdin, "{line}")
            .and_then(|()| stdin.flush())
            .map_err(|error| Error::io("signalling the update helper", error))
    }

    /// After preservation and `HealthStore::commit_install`, right before the
    /// app exits. The helper then waits for every process from the bundle.
    pub fn commit(&mut self, background: bool) -> Result<(), Error> {
        self.committed = true;
        self.send(if background {
            "commit-background"
        } else {
            "commit"
        })
    }

    /// Whether the helper is gone, without waiting for it.
    pub(super) fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    /// The quit was cancelled: the helper stops without changing anything.
    pub fn cancel(self) -> Result<Outcome, Error> {
        self.cancel_within(CANCELLED)
    }

    fn cancel_within(mut self, limit: Duration) -> Result<Outcome, Error> {
        self.send("cancel")?;
        match self.next_event(limit, &|| true)? {
            Event::Finished { outcome } => {
                // It has given up everything and only has to exit.
                let start = Instant::now();
                while !self.ended() && start.elapsed() < limit {
                    std::thread::sleep(POLL);
                }
                Ok(outcome)
            }
            event => Err(Error::new(Reason::Invalid, format!("unexpected {event:?}"))),
        }
    }
}

impl Drop for HelperHandle {
    fn drop(&mut self) {
        self.end();
    }
}

unsafe extern "C" {
    fn killpg(group: c_int, signal: c_int) -> c_int;
}

/// `leader` is a child that was started as its own group and is not reaped yet,
/// so the number is still its own.
fn end_group(leader: u32) {
    const SIGKILL: c_int = 9;
    // SAFETY: a plain system call without pointers.
    unsafe { killpg(leader as c_int, SIGKILL) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn inherited_stable_is_readable_by_0_2_1_but_nightly_opt_out_survives() {
        // v0.2.1 HandoffManifest, including its strict field policy.
        #[derive(Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Legacy {
            schema: u32,
            target: PathBuf,
            version: String,
            channel: HandoffChannel,
            cohort: Option<String>,
            #[serde(default)]
            app: Option<u32>,
        }
        let handoff = |version, on| {
            let running = crate::ReleaseTag::parse_version(version).unwrap();
            let request = crate::CheckRequest {
                running: &running,
                channel: Channel::Stable,
                native_nightly: Some(on),
                cohort: None,
            };
            serde_json::to_value(HandoffManifest::new(
                "/Applications/EVB Viewer.app".into(),
                "0.2.3".into(),
                request,
                Some(123),
            ))
            .unwrap()
        };
        let stable = handoff("0.2.1", false);
        let legacy: Legacy = serde_json::from_value(stable.clone()).unwrap();
        assert_eq!(serde_json::to_value(legacy).unwrap(), stable);
        let nightly = "0.2.2-nightly.20261228.1";
        assert_eq!(handoff(nightly, false)["native_nightly"], false);
        assert_eq!(handoff("0.2.1", true)["native_nightly"], true);
        assert!(handoff(nightly, true).get("native_nightly").is_none());
    }

    /// A helper that does what `script` says. It is no app, so macOS shows
    /// nothing about it. What it starts writes its number to `tool`.
    fn helper(script: &str) -> (tempfile::TempDir, HelperHandle) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HELPER_EXECUTABLE);
        let start = "#!/bin/sh\n/bin/sleep 30 &\necho $! > tool.new; mv tool.new tool\n";
        fs::write(&path, format!("{start}{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let handle = spawn_helper(dir.path()).unwrap();
        let start = Instant::now();
        while !dir.path().join("tool").exists() {
            assert!(start.elapsed() < Duration::from_secs(120), "no helper");
            std::thread::sleep(POLL);
        }
        (dir, handle)
    }

    fn runs(id: &str) -> bool {
        let found = Command::new("/bin/ps").args(["-p", id]).output().unwrap();
        found.status.success()
    }

    /// Whether the helper `id` and its tool are gone.
    fn all_ended(dir: &Path, id: u32) -> bool {
        let tool = fs::read_to_string(dir.join("tool")).unwrap();
        let start = Instant::now();
        while runs(tool.trim()) || runs(&id.to_string()) {
            if start.elapsed() > Duration::from_secs(5) {
                return false;
            }
            std::thread::sleep(POLL);
        }
        true
    }

    const READY_LINE: &str = r#"echo '{"event":"ready","version":"0.2.0"}'"#;

    #[test]
    fn a_helper_that_never_answers_is_ended_at_the_limit_and_by_cancel() {
        for cancelled in [false, true] {
            let (dir, mut handle) = helper("wait");
            let id = handle.id();
            let start = Instant::now();
            let refused = if cancelled {
                handle.wait_ready(&|| start.elapsed() < Duration::from_millis(200))
            } else {
                handle.ready_within(Duration::from_millis(200), &|| true)
            };
            let reason = if cancelled {
                Reason::Cancelled
            } else {
                Reason::Io
            };
            assert_eq!(refused.unwrap_err().reason, reason);
            assert!(start.elapsed() < Duration::from_secs(10));
            assert!(all_ended(dir.path(), id), "cancelled: {cancelled}");
        }
    }

    /// What it started keeps its output open.
    #[test]
    fn a_helper_that_ends_without_an_answer_is_noticed() {
        let (dir, mut handle) = helper("exit 3");
        let start = Instant::now();
        let refused = handle.wait_ready(&|| true).unwrap_err();
        assert!(refused.detail.contains("exited early"), "{refused:?}");
        assert!(start.elapsed() < Duration::from_secs(10));
        let tool = fs::read_to_string(dir.path().join("tool")).unwrap();
        let _ = Command::new("/bin/kill").arg(tool.trim()).status();
    }

    #[test]
    fn a_ready_helper_that_ignores_cancel_is_ended() {
        for cancel in [false, true] {
            let (dir, mut handle) = helper(&format!("{READY_LINE}\nwait"));
            let id = handle.id();
            assert_eq!(handle.wait_ready(&|| true).unwrap(), "0.2.0");
            if cancel {
                assert!(handle.cancel_within(Duration::from_millis(200)).is_err());
            } else {
                drop(handle);
            }
            assert!(all_ended(dir.path(), id), "cancel: {cancel}");
        }
    }

    #[test]
    fn a_helper_that_was_told_to_go_on_is_never_ended() {
        let (dir, mut handle) = helper(&format!("{READY_LINE}\nread go\necho $go > told\nwait"));
        let id = handle.id();
        handle.wait_ready(&|| true).unwrap();
        handle.commit(false).unwrap();
        drop(handle);
        std::thread::sleep(Duration::from_millis(500));
        let told = fs::read_to_string(dir.path().join("told")).unwrap();
        let alive = runs(&id.to_string());
        end_group(id);
        assert_eq!((told.trim(), alive), ("commit", true));
    }
}
