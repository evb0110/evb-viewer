//! Linux update handoff: the deb is installed as root by `evb-update-helper`,
//! which polkit starts after the system's own password dialog
//! (docs/gpui-migration.md D18, section 13.1).
//!
//! The helper trusts nothing from the user's side. The app sends a release tag
//! and the bytes of the deb on standard input, never a path. The helper then
//!
//! - checks for interrupted system work without configuring packages, reads
//!   the installed version from dpkg and refuses to go back;
//! - selects the release and fetches GitHub's digest again itself and copies
//!   the bytes into a directory only root can enter ([`Updater::receive`]);
//! - checks package name, architecture and version inside the deb;
//! - lets apt resolve dependencies and take its lock while the app is open,
//!   so whatever is likely to fail does so before anything closes;
//! - says `ready`, answers [`COMMIT`] with `committed` and installs only after
//!   the app exited, in a system unit of its own that a logout does not end.
//!
//! Until it is ready the installer also ends when the app lets go of its input,
//! and every tool it asks has a limit. A tool that changes packages is never
//! ended, only no longer waited for.
//!
//! No service stays behind. The user's half of the restart is
//! `evb-update-helper --relaunch`. It says `ready` once it holds
//! [`HANDOFF_LOCK_FILE`] and the room for the result, and the app commits only
//! then. It reads the installer's answers, so its own `committed` tells the app
//! that both processes are there, and only that lets the app exit. It waits for
//! the result, keeps it for the next start and opens the app again. An
//! installation that does not end in time is told to the user instead, and the
//! app stays closed, because its files may still be replaced.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::{
    Blocked, CheckRequest, Problem, PublisherPolicy, PublisherVerifier, Refusal, ReleaseTag,
    Updater, VerifiedStage,
};

#[cfg(target_os = "linux")]
mod system;
#[cfg(target_os = "linux")]
pub use system::{PATIENCE, Work, complete, install, relaunch, tell, work};

pub const HELPER_EXECUTABLE: &str = "evb-update-helper";
pub const HANDOFF_SCHEMA: u32 = 1;
/// Sent after the bytes. Anything else, or nothing, cancels the install, and so
/// does one more byte before the app exits.
pub const COMMIT: &[u8] = b"commit\n";
/// Held while the installer works and the app is closed.
pub const HANDOFF_LOCK_FILE: &str = "handoff.lock";
const RESULT_FILE: &str = "handoff-result.json";
const MAX_LINE_BYTES: usize = 16 * 1024;
/// Room beside the unpacked files for dpkg's own records.
const SPARE_BYTES: u64 = 16 * 1024 * 1024;

/// The line before the bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema: u32,
    pub tag: String,
    pub cohort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_nightly: Option<bool>,
    /// The proxy of the user's session. polkit starts the helper without it.
    pub proxy: Option<String>,
    /// How many bytes follow.
    pub size: u64,
}

/// What the helper answers: first `Ready` or `Refused`, then `Committed`, and
/// after the app's exit `Installed` or `Refused`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Reply {
    Ready,
    Committed,
    Installed,
    Refused { problem: Problem, detail: String },
}

/// Debs have no publisher signature, so nothing may ask for one.
pub struct NoPublisher;

impl PublisherVerifier for NoPublisher {
    fn verify(&self, _: &Path, _: &Path, _: &PublisherPolicy) -> Result<String, String> {
        Err("a deb has no publisher signature".into())
    }
}

/// The control fields of a deb that decide whether it is ours.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fields {
    pub package: String,
    pub version: String,
    pub architecture: String,
    pub installed_bytes: u64,
}

/// Our package as dpkg records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    /// In dpkg's spelling.
    pub version: String,
    /// False when dpkg was cut off before it had finished with the package.
    pub complete: bool,
}

/// dpkg and apt, as far as the helper uses them. Errors carry their output.
pub trait Packages {
    fn installed(&self) -> Result<Option<Installed>, String>;
    /// Refuses busy or interrupted system work without changing any package.
    fn check(&self) -> Result<(), String>;
    fn fields(&self, deb: &Path) -> Result<Fields, String>;
    /// Free space where the package unpacks, if it can be told.
    fn free_bytes(&self) -> Option<u64>;
    /// Resolves and downloads dependencies without installing anything.
    fn prepare(&self, deb: &Path) -> Result<(), String>;
    fn install(&self, deb: &Path) -> Result<(), String>;
}

/// What one helper run works on.
pub struct Site<'a> {
    pub package: &'a str,
    /// Private to root.
    pub dir: &'a Path,
    pub packages: &'a dyn Packages,
    /// Builds the updater with the request's proxy.
    pub updater: &'a dyn Fn(Option<&str>) -> Result<Updater, Refusal>,
}

/// One install, from the request line to the last answer. Returns early,
/// with nothing changed, when the app goes away without a commit.
pub fn serve(site: &Site<'_>, input: &mut dyn Read, output: &mut dyn Write) {
    let (tag, stage) = match prepare(site, input) {
        Ok(prepared) => prepared,
        Err(Blocked { problem, detail }) => {
            answer(output, &Reply::Refused { problem, detail });
            return;
        }
    };
    answer(output, &Reply::Ready);
    if committed(input, output) {
        let reply = match stage.as_ref().map(|stage| finish(site, &tag, stage)) {
            None | Some(Ok(())) => Reply::Installed,
            Some(Err(Blocked { problem, detail })) => Reply::Refused { problem, detail },
        };
        answer(output, &reply);
    }
    if stage.is_some() {
        drop(stage);
        // A copy left behind is private and the next run removes it.
        let _ = Updater::discard(site.dir);
    }
}

/// Whether the app committed and exited while somebody waits to open it again.
fn committed(input: &mut dyn Read, output: &mut dyn Write) -> bool {
    let mut word = [0; COMMIT.len()];
    if input.read_exact(&mut word).is_err() || word != *COMMIT || !answer(output, &Reply::Committed)
    {
        return false;
    }
    // The app leaves its end open, so the end of the stream is its exit.
    let mut more = Vec::new();
    input.take(1).read_to_end(&mut more).is_ok() && more.is_empty()
}

/// Everything short of installing. No stage means that this release, or a
/// newer one, was already installed by hand and only a restart is missing.
fn prepare(
    site: &Site<'_>,
    input: &mut dyn Read,
) -> Result<(ReleaseTag, Option<VerifiedStage>), Blocked> {
    let line = read_line(input).map_err(|error| Blocked::from(format!("request: {error}")))?;
    let request: Request = serde_json::from_slice(&line)
        .map_err(|error| Blocked::from(format!("request: {error}")))?;
    if request.schema != HANDOFF_SCHEMA {
        return Err(Blocked::from("the app and its helper do not match"));
    }
    let tag = ReleaseTag::parse_tag(&request.tag)
        .ok_or_else(|| Blocked::from("the request names no valid release"))?;
    // Before our directory is touched, because an earlier install may read it.
    site.packages
        .check()
        .map_err(|output| Blocked::new(apt_problem(&output), output))?;
    let (installed, complete) = installed(site)?.ok_or_else(|| {
        Blocked::from(format!(
            "{} is not installed from its package",
            site.package
        ))
    })?;
    // The new package can also mend an older one that dpkg could not finish.
    let mut bytes = input.take(request.size);
    if installed >= tag {
        if !complete {
            return Err(Blocked::new(
                Problem::Dependencies,
                "dpkg did not finish setting up the installed package",
            ));
        }
        io::copy(&mut bytes, &mut io::sink()).map_err(|error| Blocked::from(error.to_string()))?;
        if bytes.limit() != 0 {
            return Err(Blocked::new(Problem::Unverified, "the package ended early"));
        }
        return Ok((tag, None));
    }
    let updater = (site.updater)(request.proxy.as_deref())?;
    let check = CheckRequest {
        running: &installed,
        channel: updater.channel(),
        native_nightly: request.native_nightly,
        cohort: request.cohort.as_deref(),
    };
    let stage = updater.receive(&check, &tag, &mut bytes, site.dir, &NoPublisher)?;
    let deb = stage.artifact_path();
    let checked = if bytes.limit() == 0 {
        admit(site, deb, &tag, updater.target().arch.debian())
    } else {
        Err(Blocked::new(
            Problem::Unverified,
            "the app sent more than the release holds",
        ))
    };
    if let Err(refused) = checked {
        drop(stage);
        let _ = Updater::discard(site.dir);
        return Err(refused);
    }
    Ok((tag, Some(stage)))
}

fn admit(site: &Site<'_>, deb: &Path, tag: &ReleaseTag, architecture: &str) -> Result<(), Blocked> {
    let fields = site.packages.fields(deb).map_err(Blocked::from)?;
    if fields.package != site.package
        || fields.architecture != architecture
        || fields.version != debian_version(tag)
    {
        return Err(Blocked::from(format!(
            "the deb holds {} {} for {}",
            fields.package, fields.version, fields.architecture
        )));
    }
    if site
        .packages
        .free_bytes()
        .is_some_and(|free| free < fields.installed_bytes.saturating_add(SPARE_BYTES))
    {
        return Err(Blocked::new(
            Problem::NoSpace,
            format!("{} bytes are needed to unpack", fields.installed_bytes),
        ));
    }
    site.packages
        .prepare(deb)
        .map_err(|output| Blocked::new(apt_problem(&output), output))
}

/// dpkg's record decides, not apt's exit status.
fn finish(site: &Site<'_>, tag: &ReleaseTag, stage: &VerifiedStage) -> Result<(), Blocked> {
    let output = site.packages.install(stage.artifact_path()).err();
    if installed(site)?.is_some_and(|(version, complete)| complete && version == *tag) {
        return Ok(());
    }
    let output = output.unwrap_or_else(|| "apt reported success without installing".into());
    Err(Blocked::new(apt_problem(&output), output))
}

/// The installed version, and whether dpkg finished with it.
fn installed(site: &Site<'_>) -> Result<Option<(ReleaseTag, bool)>, Blocked> {
    let Some(Installed { version, complete }) = site.packages.installed().map_err(Blocked::from)?
    else {
        return Ok(None);
    };
    ReleaseTag::parse_version(&version.replacen('~', "-", 1))
        .map(|tag| Some((tag, complete)))
        .ok_or_else(|| Blocked::from(format!("dpkg reports the unknown version {version}")))
}

/// Debian sorts `~` before the end, so a Nightly stays below its release.
fn debian_version(tag: &ReleaseTag) -> String {
    tag.version().replacen('-', "~", 1)
}

/// What apt's own words, always in the C locale, mean for the user.
fn apt_problem(output: &str) -> Problem {
    let says = |phrases: &[&str]| phrases.iter().any(|phrase| output.contains(phrase));
    if says(&[
        "Could not get lock",
        "Unable to lock",
        "Unable to acquire",
        "is another process using it",
        "locked by another process",
        "is still being installed",
    ]) {
        Problem::Busy
    } else if says(&["No space left on device", "enough free space"]) {
        Problem::NoSpace
    } else if says(&[
        "dpkg was interrupted",
        "Cannot read dpkg journal",
        "unmet dependencies",
        "held broken packages",
        "Unable to correct problems",
        "remove is disabled",
        "dependency problems",
    ]) {
        Problem::Dependencies
    } else if says(&["Failed to fetch", "Unable to fetch", "Could not resolve"]) {
        Problem::Network
    } else {
        Problem::Other
    }
}

/// Reads one line without a byte of what follows it.
pub fn read_line(input: &mut dyn Read) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    let mut byte = [0];
    while line.len() <= MAX_LINE_BYTES && input.read(&mut byte)? == 1 {
        if byte[0] == b'\n' {
            return Ok(line);
        }
        line.push(byte[0]);
    }
    Err(io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "the line has no end",
    ))
}

/// False when nobody waits for the answer.
fn answer(output: &mut dyn Write, reply: &Reply) -> bool {
    let mut line = serde_json::to_vec(reply).expect("a reply is plain data");
    line.push(b'\n');
    output
        .write_all(&line)
        .and_then(|()| output.flush())
        .is_ok()
}

/// The line before the answers in the result.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Attempted {
    tag: String,
}

/// The result while the waiter has not finished it.
fn partial(staging: &Path) -> PathBuf {
    staging.join(format!("{RESULT_FILE}.partial"))
}

/// When a waiter left its result, or began with the file for one. `None` when
/// there is neither.
pub fn traces(staging: &Path) -> Option<SystemTime> {
    [staging.join(RESULT_FILE), partial(staging)]
        .iter()
        .filter_map(|path| fs::metadata(path).and_then(|found| found.modified()).ok())
        .max()
}

/// Removes what a waiter that was ended left instead of a result. Call only
/// while no waiter works.
pub fn remove_partial(staging: &Path) {
    let _ = fs::remove_file(partial(staging));
}

/// What the last handoff left in the app's staging directory, and the release it
/// was to install if the waiter was told. Reported once.
pub fn take_result(staging: &Path) -> io::Result<Option<(Reply, Option<ReleaseTag>)>> {
    let path = staging.join(RESULT_FILE);
    let bytes = match fs::read(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        bytes => bytes?,
    };
    fs::remove_file(&path)?;
    let tag = bytes
        .split(|byte| *byte == b'\n')
        .next()
        .and_then(|line| serde_json::from_slice::<Attempted>(line).ok())
        .and_then(|attempted| ReleaseTag::parse_tag(&attempted.tag));
    Ok(Some((last_reply(&bytes), tag)))
}

fn last_reply(bytes: &[u8]) -> Reply {
    bytes
        .split(|byte| *byte == b'\n')
        .rfind(|line| !line.is_empty())
        .and_then(|line| serde_json::from_slice(line).ok())
        .filter(|reply| matches!(reply, Reply::Installed | Reply::Refused { .. }))
        .unwrap_or_else(|| Reply::Refused {
            problem: Problem::Other,
            detail: "the installer ended without an answer".into(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apt_output_names_what_the_user_can_do() {
        for (output, problem) in [
            (
                "E: Could not get lock /var/lib/dpkg/lock-frontend. It is held by process 812 (unattended-upgr)\nE: Unable to acquire the dpkg frontend lock (/var/lib/dpkg/lock-frontend), is another process using it?",
                Problem::Busy,
            ),
            (
                "dpkg: error: dpkg frontend lock was locked by another process with pid 7\nE: Unable to lock the administration directory (/var/lib/dpkg/), is another process using it?",
                Problem::Busy,
            ),
            (
                "The following packages have unmet dependencies:\n evb-viewer-next : Depends: libc6 (>= 2.39) but 2.35 is to be installed\nE: Unable to correct problems, you have held broken packages.",
                Problem::Dependencies,
            ),
            (
                "E: Packages need to be removed but remove is disabled.",
                Problem::Dependencies,
            ),
            (
                "E: You don't have enough free space in /var/cache/apt/archives/.",
                Problem::NoSpace,
            ),
            (
                "dpkg: error processing archive x.deb (--unpack):\n cannot copy extracted data for './opt/x' to '/opt/x.dpkg-new': failed to write (No space left on device)",
                Problem::NoSpace,
            ),
            (
                "E: Failed to fetch http://archive.ubuntu.com/x.deb  Temporary failure resolving 'archive.ubuntu.com'\nE: Unable to fetch some archives, maybe run apt-get update or try with --fix-missing?",
                Problem::Network,
            ),
            ("E: dpkg was interrupted", Problem::Dependencies),
        ] {
            assert_eq!(apt_problem(output), problem, "{output}");
        }
    }

    #[test]
    fn a_nightly_keeps_its_place_below_the_release_in_dpkg() {
        let tag = |text| ReleaseTag::parse_tag(text).unwrap();
        assert_eq!(
            debian_version(&tag("v0.1.638-nightly.20261225.2")),
            "0.1.638~nightly.20261225.2"
        );
        assert_eq!(debian_version(&tag("v0.1.638")), "0.1.638");
    }

    #[test]
    fn a_line_ends_where_the_bytes_begin() {
        let mut input: &[u8] = b"{}\n\x00\nrest";
        assert_eq!(read_line(&mut input).unwrap(), b"{}");
        assert_eq!(input, b"\x00\nrest");
        assert!(read_line(&mut &b"no end"[..]).is_err());
        let long = vec![b'x'; MAX_LINE_BYTES + 2];
        assert!(read_line(&mut long.as_slice()).is_err());
    }

    #[test]
    fn the_last_answer_is_reported_once() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(take_result(dir.path()).unwrap(), None);
        let silent = || Reply::Refused {
            problem: Problem::Other,
            detail: "the installer ended without an answer".into(),
        };
        for (written, expected, tag) in [
            ("{\"state\":\"installed\"}\n", Reply::Installed, None),
            (
                "{\"tag\":\"v0.2.0\"}\n{\"state\":\"installed\"}\n\n",
                Reply::Installed,
                Some("0.2.0"),
            ),
            ("{\"tag\":\"v0.2.0\"}\n\n", silent(), Some("0.2.0")),
            (
                "{\"state\":\"refused\",\"problem\":\"no-space\",\"detail\":\"full\"}\n",
                Reply::Refused {
                    problem: Problem::NoSpace,
                    detail: "full".into(),
                },
                None,
            ),
            ("", silent(), None),
        ] {
            fs::write(dir.path().join(RESULT_FILE), written).unwrap();
            let tag = tag.map(|version| ReleaseTag::parse_version(version).unwrap());
            assert_eq!(take_result(dir.path()).unwrap(), Some((expected, tag)));
            assert_eq!(take_result(dir.path()).unwrap(), None);
        }
    }
}
