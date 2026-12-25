//! The app's side of the handoff, and the line protocol on the helper's
//! stdin and stdout.
//!
//! Helper stdout, one JSON object per line: `{"event":"ready",…}` once it holds
//! the staging lock and everything verified, or `{"event":"refused",…}`; then
//! `{"event":"finished","outcome":…}`. App to helper stdin: `commit` after
//! preservation, right before the app exits, or `cancel`. End of input
//! without `commit` (the app crashed or dropped the handle) cancels.

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde::{Deserialize, Serialize};

use super::install::{Launcher, Outcome, Recheck, Session, Timeouts};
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
    /// The running app, if it is not the one at `target`. That one can be older.
    #[serde(default)]
    pub app: Option<u32>,
}

impl HandoffManifest {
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
    Commit,
    Cancel,
}

/// Reads the app's decision. Anything but `commit` cancels.
fn read_decision(input: &mut impl BufRead) -> Decision {
    let mut line = String::new();
    match input.read_line(&mut line) {
        Ok(_) if line == "commit\n" => Decision::Commit,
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
        Decision::Commit => session.apply(config.launcher, config.timeouts),
        Decision::Cancel => session.cancel(),
    };
    Event::Finished {
        outcome: outcome.clone(),
    }
    .emit(output);
    outcome.exit_code()
}

/// A started helper, from the app's side.
pub struct HelperHandle {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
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
    let stdout = BufReader::new(
        child
            .stdout
            .take()
            .ok_or_else(|| Error::new(Reason::Io, "no helper stdout"))?,
    );
    Ok(HelperHandle {
        child,
        stdin,
        stdout,
    })
}

impl HelperHandle {
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    fn next_event(&mut self) -> Result<Event, Error> {
        let mut line = String::new();
        let read = self
            .stdout
            .read_line(&mut line)
            .map_err(|error| Error::io("reading the update helper", error))?;
        if read == 0 {
            let status = self
                .child
                .wait()
                .map_err(|error| Error::io("waiting for the update helper", error))?;
            return Err(Error::new(
                Reason::Io,
                format!("the update helper exited early ({status})"),
            ));
        }
        serde_json::from_str(&line).map_err(|error| {
            Error::new(
                Reason::Invalid,
                format!("update helper said {line:?}: {error}"),
            )
        })
    }

    /// Blocks until the helper holds the staging lock and verified the update
    /// against the installed app, or refused. Returns the version it will install.
    pub fn wait_ready(&mut self) -> Result<String, Error> {
        match self.next_event()? {
            Event::Ready { version } => Ok(version),
            Event::Refused { reason, detail } => {
                let _ = self.child.wait();
                Err(Error::new(reason, detail))
            }
            Event::Finished { outcome } => Err(Error::new(
                Reason::Invalid,
                format!("finished before ready: {outcome:?}"),
            )),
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
    pub fn commit(&mut self) -> Result<(), Error> {
        self.send("commit")
    }

    /// Whether the helper is gone, without waiting for it.
    pub(super) fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    /// The quit was cancelled: the helper stops without changing anything.
    pub fn cancel(mut self) -> Result<Outcome, Error> {
        self.send("cancel")?;
        self.finish()
    }

    /// The helper's final outcome (tests; the app has exited by then).
    pub fn finish(mut self) -> Result<Outcome, Error> {
        let outcome = match self.next_event()? {
            Event::Finished { outcome } => outcome,
            event => return Err(Error::new(Reason::Invalid, format!("unexpected {event:?}"))),
        };
        let _ = self.child.wait();
        Ok(outcome)
    }
}
