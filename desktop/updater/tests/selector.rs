//! End-to-end selection against private HTTPS with separate Landing, REST,
//! Next download and decoy Electron routes. The staged bytes are inert synthetic fixtures.
#![cfg(feature = "fixture")]

#[path = "selector/server.rs"]
mod server;

#[path = "selector/linux.rs"]
mod linux;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use evb_updater::{
    Arch, Candidate, Channel, CheckRequest, Disposition, Os, Problem, PublisherEvidence,
    PublisherPolicy, PublisherVerifier, Refusal, ReleaseTag, Selection, Target, Updater,
    fixture::{self, Computer, FixtureConfig},
};
use serde_json::{Value, json};
use server::{Response, Server};
use sha2::{Digest, Sha256, Sha512};
use std::{
    fs,
    ops::ControlFlow,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

const LATEST: &str = "/landing/api/releases/latest";
const NATIVE_MAC: &str = "/landing/api/releases/native-nightly?platform=mac";
const NEXT: &str = "/landing/api/releases/next";
const REST: &str = "/api/repos/evb0110/evb-viewer/releases/tags";
const DOWNLOAD: &str = "/gh/evb0110/evb-viewer/releases/download";
const COHORT: &str = "0faa4a44-cb35-44f6-a59e-8df164165d0a";
const TAG: &str = "v0.1.631-nightly.20261220.2";
const STABLE: &str = "v0.1.630";
const BYTES: &[u8] = b"synthetic update fixture";
const WIN: Target = Target {
    os: Os::Windows,
    arch: Arch::X64,
};
const ARM: Target = Target {
    os: Os::Windows,
    arch: Arch::Arm64,
};
const MAC: Target = Target {
    os: Os::MacOs,
    arch: Arch::Arm64,
};
const LINUX: Target = Target {
    os: Os::Linux,
    arch: Arch::X64,
};
const UNSIGNED: PublisherPolicy = PublisherPolicy::WindowsUnenrolled;
const SIGNED: PublisherPolicy = PublisherPolicy::WindowsAuthenticode {
    publisher: "Example",
};
const APPLE: PublisherPolicy = PublisherPolicy::MacDeveloperId {
    team_id: "TEST000001",
    bundle_id: "com.evb.viewer.next",
};

struct Signer(&'static str);

impl PublisherVerifier for Signer {
    fn verify(
        &self,
        artifact: &Path,
        scratch: &Path,
        _: &PublisherPolicy,
    ) -> Result<String, String> {
        assert_eq!(fs::read(artifact).unwrap(), BYTES);
        assert!(scratch.is_dir());
        assert!(!self.0.is_empty(), "unenrolled path requested a publisher");
        if self.0 == "reject" {
            return Err("untrusted".into());
        }
        Ok(self.0.into())
    }
}

fn digest_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What is in the stage.
fn names(dir: &Path) -> Vec<String> {
    let names = fs::read_dir(dir).unwrap();
    let names = names.map(|it| it.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<_> = names.collect();
    names.sort();
    names
}

fn tag(text: &str) -> ReleaseTag {
    ReleaseTag::parse_tag(text).unwrap()
}

fn check(running: &ReleaseTag) -> CheckRequest<'_> {
    CheckRequest {
        running,
        native_nightly: None,
        channel: Channel::Nightly,
        cohort: None,
    }
}

fn config(server: &Server, target: Target, policy: PublisherPolicy) -> FixtureConfig {
    FixtureConfig {
        origin: server.origin.clone(),
        ca_der: server.ca.clone(),
        target,
        policy,
        channel: Channel::Nightly,
        native_only: false,
    }
}

fn landing(server: &Server, path: &str, selected: &str) {
    answer(server, path, json!({"release":{"tag":selected}}));
}

fn answer(server: &Server, path: &str, body: Value) {
    server.set(
        path,
        Response::ok(body.to_string())
            .header(
                "Set-Cookie",
                &format!("evb_release_cohort={COHORT}; Path=/; HttpOnly"),
            )
            .header(
                "Set-Cookie",
                "evb_release_cohort=; Max-Age=0; Path=/api/releases/latest",
            ),
    );
}

struct Release {
    server: Server,
    tag: String,
    record: Value,
    feed: String,
    metadata: String,
    artifact: String,
}

impl Release {
    fn new(target: Target, version_tag: &str) -> Self {
        Self::for_product(target, version_tag, false)
    }

    fn for_product(target: Target, version_tag: &str, native_nightly: bool) -> Self {
        Self::on(Server::new(), target, version_tag, native_nightly)
    }

    fn on(server: Server, target: Target, version_tag: &str, native_nightly: bool) -> Self {
        let version = &version_tag[1..];
        let nightly = tag(version_tag).channel() == Channel::Nightly;
        let (feed_name, product, github) = if native_nightly {
            (
                "native-nightly",
                "EVB-Viewer",
                format!("native-{version_tag}"),
            )
        } else if nightly {
            ("next", "EVB-Viewer-Next", format!("next-{version_tag}"))
        } else {
            ("latest", "EVB-Viewer", version_tag.to_owned())
        };
        let (system, suffix) = match target {
            WIN => ("win-x64", "x64-setup.exe"),
            ARM => ("win-arm64", "arm64-setup.exe"),
            MAC => ("mac", "arm64.zip"),
            // Only the deb. This name appears in no release.
            LINUX => ("linux", "amd64.deb"),
            _ => unreachable!(),
        };
        let metadata = format!("{feed_name}-{system}.yml");
        let artifact = format!("{product}-{version}-{suffix}");
        let digest = STANDARD.encode(Sha512::digest(BYTES));
        let feed = format!(
            "version: {version}\nfiles:\n  - url: {artifact}\n    sha512: {digest}\n    size: {}\npath: {artifact}\nsha512: {digest}\nreleaseDate: '2026-12-20T00:00:00.000Z'\n",
            BYTES.len()
        );
        if native_nightly {
            landing(&server, LATEST, "v0.2.0");
            let endpoint = if target == MAC {
                NATIVE_MAC
            } else {
                "/landing/api/releases/native-nightly?platform=all"
            };
            landing(&server, endpoint, &github);
        } else if nightly {
            landing(&server, LATEST, "v9.0.0");
            landing(&server, NEXT, &github);
        }
        let mut files = vec![(&metadata, feed.as_bytes()), (&artifact, BYTES)];
        if target == LINUX {
            files.remove(0);
        }
        let assets = files.into_iter().map(|(name, bytes)| {
            let download = format!("{DOWNLOAD}/{github}/{name}");
            let asset = format!("/assets/{version_tag}/{name}?signed=1");
            server.redirect(&download, 302, &asset);
            server.set(&asset, Response::ok(bytes));
            let channel = if nightly { "nightly/" } else { "" };
            let key = format!("{channel}releases/{version_tag}/{name}");
            let object = format!("/objects/{key}?signature=1");
            server.redirect(&format!("/mirror/{key}"), 307, &object);
            server.set(&object, Response::ok(bytes));
            json!({"name":name, "size":bytes.len(), "state":"uploaded", "digest":format!("sha256:{}",digest_hex(bytes)), "browser_download_url":format!("{}{download}",server.origin)})
        });
        let assets: Vec<Value> = assets.collect();
        let record = json!({"tag_name":github,"draft":false,"prerelease":nightly,"assets":assets});
        let release = Self {
            server,
            tag: github,
            record,
            feed,
            metadata,
            artifact,
        };
        release.publish();
        if !nightly {
            release.select();
        }
        release
    }

    fn publish(&self) {
        self.server.set(
            &format!("{REST}/{}", self.tag),
            Response::ok(self.record.to_string()),
        );
    }

    /// Landing's Stable answer, which relays the digests GitHub computed.
    fn select(&self) {
        let relayed = self.record["assets"].as_array().unwrap().iter();
        let files: Vec<Value> = relayed
            .map(|asset| {
                let digest = asset["digest"].as_str().unwrap();
                json!({"name":asset["name"],"size":asset["size"],"sha256":digest.replace("sha256:", "")})
            })
            .collect();
        answer(
            &self.server,
            LATEST,
            json!({"release":{"tag":self.tag},"updateFiles":files}),
        );
    }

    fn mirrored(&self, name: &str) -> String {
        format!("/objects/releases/{}/{name}?signature=1", self.tag)
    }

    /// GitHub answers nothing useful, neither its record nor its files.
    fn block_github(&self, status: u16) {
        for path in [
            format!("{REST}/{}", self.tag),
            self.download(&self.metadata),
            self.download(&self.artifact),
        ] {
            self.server.set(&path, Response::status(status));
        }
    }

    fn replace_feed(&mut self, feed: String) {
        let asset = &mut self.record["assets"][0];
        asset["size"] = json!(feed.len());
        asset["digest"] = json!(format!("sha256:{}", digest_hex(feed.as_bytes())));
        self.server
            .set(&self.download(&self.metadata), Response::ok(feed.clone()));
        self.feed = feed;
        self.publish();
    }

    fn download(&self, name: &str) -> String {
        format!("{DOWNLOAD}/{}/{name}", self.tag)
    }

    fn updater(&self, target: Target, policy: PublisherPolicy) -> Updater {
        let channel = if self.tag.starts_with("next-") {
            Channel::Nightly
        } else {
            Channel::Stable
        };
        Updater::fixture(FixtureConfig {
            channel,
            ..config(&self.server, target, policy)
        })
        .unwrap()
    }
}

fn available(updater: &Updater, request: &CheckRequest<'_>) -> Candidate {
    let selection = updater.check(request).unwrap();
    let Selection::Available(candidate) = selection else {
        panic!("expected candidate, got {selection:?}")
    };
    candidate
}

#[test]
fn next_refuses_electron_offers_even_when_the_version_matches() {
    let mut release = Release::new(WIN, TAG);
    let updater = release.updater(WIN, UNSIGNED);
    let running = tag(STABLE);
    let request = check(&running);
    for bad in [
        TAG,
        "v9.0.0",
        "next-v9.0.0",
        "next-next-v1.0.2-nightly.20261220.1",
    ] {
        landing(&release.server, NEXT, bad);
        assert!(updater.check(&request).is_err(), "{bad}");
    }
    assert!(
        release
            .server
            .requests()
            .iter()
            .all(|(path, _)| path == NEXT)
    );
    landing(&release.server, NEXT, &format!("next-{TAG}"));
    release.record["tag_name"] = json!(TAG);
    release.publish();
    assert!(matches!(updater.check(&request), Err(Refusal::Metadata(_))));
    release.record["tag_name"] = json!(format!("next-{TAG}"));
    release.record["assets"][0]["name"] = json!("latest-win-x64.yml");
    release.publish();
    assert!(matches!(
        updater.check(&request),
        Ok(Selection::NoFeed { .. })
    ));
    assert!(
        !release
            .server
            .requests()
            .iter()
            .any(|(path, _)| path.starts_with(LATEST) || path.starts_with(DOWNLOAD))
    );
}

#[test]
fn authenticated_download_and_locked_handoff_for_each_direct_target() {
    for (target, policy, signer) in [
        (WIN, UNSIGNED, ""),
        (ARM, SIGNED, "Example"),
        (MAC, APPLE, "TEST000001"),
        (LINUX, PublisherPolicy::LinuxPackage, ""),
    ] {
        let release = Release::new(target, TAG);
        let updater = release.updater(target, policy);
        let running = tag(STABLE);
        let request = check(&running);
        let candidate = available(&updater, &request);
        assert_eq!(candidate.cohort.as_deref(), Some(COHORT));
        assert_eq!(candidate.artifact_name(), release.artifact);
        assert_eq!(candidate.size(), BYTES.len() as u64);
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let stage = updater
            .stage(&request, &candidate, dir, &Signer(signer), |_| {
                ControlFlow::Continue(())
            })
            .unwrap();
        assert_eq!(stage.tag(), &tag(TAG));
        assert_eq!(stage.sha256_hex(), digest_hex(BYTES));
        assert_eq!(fs::read(stage.artifact_path()).unwrap(), BYTES);
        let expected = if signer.is_empty() {
            PublisherEvidence::UnenrolledIndependentDigest
        } else {
            PublisherEvidence::Verified {
                subject: signer.into(),
            }
        };
        assert_eq!(stage.publisher(), &expected);
        assert_eq!(Updater::discard(dir), Err(Refusal::Busy));
        assert!(matches!(
            updater.recheck(&request, dir, &Signer(signer)),
            Err(Refusal::Busy)
        ));
        assert!(matches!(
            updater.stage(&request, &candidate, dir, &Signer(signer), |_| {
                ControlFlow::Continue(())
            }),
            Err(Refusal::Busy)
        ));
        #[cfg(unix)]
        assert!(matches!(
            fs::File::open(stage.artifact_path()).unwrap().try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        #[cfg(windows)]
        assert!(fs::remove_file(stage.artifact_path()).is_err());
        drop(stage);
        let request = CheckRequest {
            cohort: Some(COHORT),
            ..request
        };
        drop(updater.recheck(&request, dir, &Signer(signer)).unwrap());
        let requests = release.server.requests();
        assert_eq!(
            requests
                .iter()
                .filter(|(path, _)| path == &format!("{REST}/next-{TAG}"))
                .count(),
            3
        );
        for (index, (path, headers)) in requests.iter().enumerate() {
            let cookie = headers
                .to_lowercase()
                .contains(&format!("cookie: evb_release_cohort={COHORT}"));
            assert_eq!(cookie, index > 0 && path == NEXT, "{path}");
        }
        fs::write(dir.join("handoff.json"), "keep").unwrap();
        Updater::discard(dir).unwrap();
        assert!(!dir.join("stage.json").exists());
        assert!(!dir.join(release.staged()).exists());
        assert_eq!(fs::read(dir.join("handoff.json")).unwrap(), b"keep");
    }
}

#[test]
fn next_honors_withdrawal_and_is_forward_only() {
    let release = Release::new(WIN, TAG);
    let updater = release.updater(WIN, UNSIGNED);
    let running = tag(TAG);
    let request = check(&running);
    let stable = CheckRequest {
        channel: Channel::Stable,
        ..request
    };
    assert!(matches!(
        updater.check(&stable),
        Err(Refusal::UnsupportedTarget(_))
    ));
    assert!(release.server.requests().is_empty());
    assert!(
        matches!(updater.check(&request), Ok(Selection::UpToDate { latest: Some(t), .. }) if t == running)
    );
    landing(&release.server, NEXT, "next-v0.1.631-nightly.20261220.1");
    assert!(
        matches!(updater.check(&request), Ok(Selection::UpToDate { latest: Some(t), .. }) if t < running)
    );
    release.server.set(NEXT, none_eligible());
    assert!(matches!(
        updater.check(&request),
        Ok(Selection::UpToDate { latest: None, .. })
    ));
    release.server.set(NEXT, Response::status(500));
    assert!(matches!(
        updater.check(&request),
        Err(Refusal::Unavailable(_))
    ));
    assert!(
        release
            .server
            .requests()
            .iter()
            .all(|(path, _)| path == NEXT)
    );
}

#[test]
fn rest_must_authenticate_both_assets_even_with_a_healthy_mirror() {
    let mut release = Release::new(WIN, TAG);
    let updater = release.updater(WIN, UNSIGNED);
    let running = tag(STABLE);
    let request = check(&running);
    let original = release.record.clone();
    for (pointer, bad) in [
        ("/tag_name", json!(STABLE)),
        ("/draft", json!(true)),
        ("/prerelease", json!(false)),
        ("/assets/0/state", json!("new")),
        ("/assets/1/size", json!(0)),
        ("/assets/1/size", json!(1073741825)),
        ("/assets/1/name", json!(release.metadata)),
        ("/assets/0/digest", Value::Null),
        ("/assets/1/digest", json!("sha256:abcd")),
        (
            "/assets/1/digest",
            json!(format!("sha256:{}", "A".repeat(64))),
        ),
        (
            "/assets/0/browser_download_url",
            json!("https://invalid.example/feed"),
        ),
        (
            "/assets/1/browser_download_url",
            json!(format!(
                "{}?alt=1",
                original["assets"][1]["browser_download_url"]
                    .as_str()
                    .unwrap()
            )),
        ),
    ] {
        release.record = original.clone();
        *release.record.pointer_mut(pointer).unwrap() = bad;
        release.publish();
        assert!(
            matches!(updater.check(&request), Err(Refusal::Metadata(_))),
            "{pointer}"
        );
    }
    release.record = original;
    release.record["assets"].as_array_mut().unwrap().remove(0);
    release.publish();
    assert!(matches!(
        updater.check(&request),
        Ok(Selection::NoFeed { .. })
    ));
    assert!(
        !release
            .server
            .requests()
            .iter()
            .any(|(path, _)| path.starts_with("/mirror/") || path.starts_with(DOWNLOAD))
    );
}

#[test]
fn refuses_authenticated_wrong_arch_size_or_sha512_and_changed_downloads() {
    let mut release = Release::new(WIN, TAG);
    let updater = release.updater(WIN, UNSIGNED);
    let running = tag(STABLE);
    let request = check(&running);
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let original = release.feed.clone();
    for altered in [
        original.replace("x64", "arm64"),
        original.replace("size: 24", "size: 25"),
        original.replace(
            "  - url:",
            "  - url: /wrong\n    size: 1\n    sha512: invalid\n  - url:",
        ),
    ] {
        assert_ne!(altered, original);
        release.replace_feed(altered);
        assert!(matches!(updater.check(&request), Err(Refusal::Metadata(_))));
    }
    release.replace_feed(original.replace(
        &STANDARD.encode(Sha512::digest(BYTES)),
        &STANDARD.encode([0_u8; 64]),
    ));
    let candidate = available(&updater, &request);
    assert!(matches!(
        updater.stage(&request, &candidate, dir, &Signer(""), |_| {
            ControlFlow::Continue(())
        }),
        Err(Refusal::Integrity(_))
    ));
    release.replace_feed(original);
    release.record["assets"][1]["digest"] = json!(format!("sha256:{}", "0".repeat(64)));
    release.publish();
    let candidate = available(&updater, &request);
    assert!(matches!(
        updater.stage(&request, &candidate, dir, &Signer(""), |_| {
            ControlFlow::Continue(())
        }),
        Err(Refusal::Integrity(_))
    ));
    assert!(!dir.join("stage.json").exists());
    assert_eq!(names(dir), [".lock"]);
    release.record["assets"][0]["digest"] = json!(format!("sha256:{}", "0".repeat(64)));
    release.publish();
    assert!(matches!(updater.check(&request), Err(Refusal::Metadata(_))));
}

#[test]
fn refuses_untrusted_tls_and_unsupported_distribution_or_policy() {
    let release = Release::new(WIN, TAG);
    let mut bad = config(&release.server, WIN, UNSIGNED);
    bad.ca_der = Server::new().ca.clone();
    let updater = Updater::fixture(bad).unwrap();
    assert!(matches!(
        updater.check(&check(&tag(STABLE))),
        Err(Refusal::Unavailable(_))
    ));
    assert!(release.server.requests().is_empty());
    for origin in [
        "http://127.0.0.1:123",
        "https://localhost:123",
        "https://127.0.0.1:123@external.invalid",
        "https://127.0.0.1:0",
    ] {
        let mut bad = config(&release.server, WIN, UNSIGNED);
        bad.origin = origin.into();
        assert!(matches!(
            Updater::fixture(bad),
            Err(Refusal::UnsupportedTrustPath(_))
        ));
    }
    assert!(matches!(
        Updater::for_this_build(),
        Err(Refusal::UnsupportedTarget(_))
    ));
    for (target, policy) in [
        (MAC, UNSIGNED),
        (LINUX, UNSIGNED),
        (WIN, PublisherPolicy::LinuxPackage),
    ] {
        assert!(matches!(
            Updater::fixture(config(&release.server, target, policy)),
            Err(Refusal::UnsupportedTrustPath(_))
        ));
    }
    let old_mac = Target {
        arch: Arch::X64,
        ..MAC
    };
    assert!(matches!(
        Updater::fixture(config(&release.server, old_mac, UNSIGNED)),
        Err(Refusal::UnsupportedTarget(_))
    ));
}

#[test]
fn next_never_falls_back_to_electron_mirrors_or_follows_foreign_redirects() {
    let release = Release::new(WIN, TAG);
    let updater = release.updater(WIN, UNSIGNED);
    let running = tag(STABLE);
    let request = check(&running);
    let server = &release.server;
    let candidate = available(&updater, &request);
    let root = tempfile::tempdir().unwrap();
    server.redirect(&release.download(&release.artifact), 302, "/forbidden");
    assert!(
        updater
            .stage(&request, &candidate, root.path(), &Signer(""), |_| {
                ControlFlow::Continue(())
            })
            .is_err()
    );
    server.set(
        &release.download(&release.artifact),
        Response::ok(vec![0; BYTES.len()]),
    );
    assert!(matches!(
        updater.stage(&request, &candidate, root.path(), &Signer(""), |_| {
            ControlFlow::Continue(())
        }),
        Err(Refusal::Integrity(_))
    ));
    for (path, target) in [
        (release.download(&release.metadata), "/forbidden"),
        (format!("{REST}/next-{TAG}"), "/assets/forbidden"),
        (NEXT.to_owned(), "/assets/forbidden"),
    ] {
        server.redirect(&path, 302, target);
        assert!(updater.check(&request).is_err());
    }
    assert!(
        !server
            .requests()
            .iter()
            .any(|(path, _)| path.starts_with("/mirror/")
                || path.starts_with("/objects/")
                || path.starts_with(LATEST)
                || path.ends_with("forbidden"))
    );
}

#[test]
fn stage_and_handoff_repeat_eligibility_authentication_and_publisher_checks() {
    let mut release = Release::new(WIN, TAG);
    let updater = release.updater(WIN, SIGNED);
    let running = tag(STABLE);
    let request = check(&running);
    let candidate = available(&updater, &request);
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let stage = || {
        updater.stage(&request, &candidate, dir, &Signer("Example"), |_| {
            ControlFlow::Continue(())
        })
    };
    let handoff = || updater.recheck(&request, dir, &Signer("Example"));
    let receipt = dir.join("stage.json");
    let artifact = dir.join(release.staged());
    let gone = || assert!(!receipt.exists() && !artifact.exists());
    let server = &release.server;

    server.set(NEXT, none_eligible());
    assert!(matches!(stage(), Err(Refusal::Withdrawn { .. })));
    gone();
    landing(server, NEXT, &format!("next-{TAG}"));
    assert!(matches!(
        updater.stage(&request, &candidate, dir, &Signer("Other"), |_| {
            ControlFlow::Continue(())
        }),
        Err(Refusal::Publisher(_))
    ));
    gone();
    drop(stage().unwrap());
    assert!(matches!(
        updater.recheck(&request, dir, &Signer("reject")),
        Err(Refusal::Publisher(_))
    ));
    gone();

    drop(stage().unwrap());
    for status in [403, 429, 500] {
        server.set(&format!("{REST}/next-{TAG}"), Response::status(status));
        let refusal = handoff().err().unwrap();
        assert_eq!(refusal.disposition(), Disposition::Retry);
        assert!(receipt.exists() && artifact.exists());
    }
    release.publish();
    drop(handoff().unwrap());
    // An outage, also one that only a proxy in front of the website reports.
    for status in [502, 503] {
        server.set(NEXT, Response::status(status));
        let refusal = handoff().err().unwrap();
        assert!(matches!(refusal, Refusal::Unavailable(_)));
        assert_eq!(refusal.disposition(), Disposition::Retry);
        assert!(receipt.exists() && artifact.exists());
    }
    landing(server, NEXT, &format!("next-{TAG}"));
    drop(handoff().unwrap());
    server.set(NEXT, none_eligible());
    assert!(matches!(handoff(), Err(Refusal::Withdrawn { .. })));
    gone();
    assert!(matches!(
        updater.check(&request),
        Ok(Selection::UpToDate { .. })
    ));
    landing(server, NEXT, &format!("next-{TAG}"));
    drop(stage().unwrap());
    landing(server, NEXT, "next-v0.1.631-nightly.20261220.3");
    assert!(matches!(handoff(), Err(Refusal::Superseded { .. })));
    gone();
    landing(server, NEXT, &format!("next-{TAG}"));
    drop(stage().unwrap());
    fs::write(&artifact, vec![0; BYTES.len()]).unwrap();
    assert!(matches!(handoff(), Err(Refusal::Integrity(_))));
    gone();
    drop(stage().unwrap());
    fs::write(&receipt, "invalid").unwrap();
    assert!(matches!(handoff(), Err(Refusal::Integrity(_))));
    gone();
    drop(stage().unwrap());
    let ahead = tag(TAG);
    assert!(matches!(
        updater.recheck(&check(&ahead), dir, &Signer("Example")),
        Err(Refusal::NotNewer { .. })
    ));
    gone();
    drop(stage().unwrap());
    release.record["assets"][1]["digest"] = json!(format!("sha256:{}", "f".repeat(64)));
    release.publish();
    assert!(matches!(handoff(), Err(Refusal::Integrity(_))));
    gone();
}

#[test]
fn interrupted_or_oversized_downloads_leave_no_handoff_and_can_retry() {
    let release = Release::new(WIN, TAG);
    let updater = release.updater(WIN, UNSIGNED);
    let running = tag(STABLE);
    let request = check(&running);
    let candidate = available(&updater, &request);
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let partial = dir.join(format!("{}.partial", release.staged()));
    fs::write(&partial, "interrupted").unwrap();
    fs::write(dir.join("stage.json.partial"), "interrupted").unwrap();
    let download = release.download(&release.artifact);
    release.server.set(
        &format!("/mirror/nightly/releases/{TAG}/{}", release.artifact),
        Response::status(503),
    );
    // Close the TLS stream after a prefix, despite a correct Content-Length.
    let mut truncated = Response::ok(BYTES);
    truncated.body.truncate(BYTES.len() / 2);
    let mut progress = Vec::new();
    release.server.set(&download, truncated);
    assert!(
        updater
            .stage(&request, &candidate, dir, &Signer(""), |p| {
                if let Some(p) = p {
                    progress.push(p);
                }
                ControlFlow::Continue(())
            })
            .is_err()
    );
    assert!(!partial.exists() && !dir.join("stage.json").exists());
    assert_eq!(progress.last(), Some(&50));
    for len in [BYTES.len() - 1, BYTES.len() + 1] {
        release.server.set(&download, Response::ok(vec![0; len]));
        assert!(matches!(
            updater.stage(&request, &candidate, dir, &Signer(""), |_| {
                ControlFlow::Continue(())
            }),
            Err(Refusal::Integrity(_))
        ));
        assert!(
            !partial.exists()
                && !dir.join("stage.json").exists()
                && !dir.join("stage.json.partial").exists()
        );
    }
    release.server.set(&download, Response::ok(BYTES));
    drop(
        updater
            .stage(&request, &candidate, dir, &Signer(""), |_| {
                ControlFlow::Continue(())
            })
            .unwrap(),
    );
    release.server.set(&download, Response::status(500));
    drop(
        updater
            .stage(&request, &candidate, dir, &Signer(""), |_| {
                ControlFlow::Continue(())
            })
            .unwrap(),
    );
}

const HALF: usize = BYTES.len() / 2;

fn tagged(response: Response, etag: &str) -> Response {
    response.header("ETag", etag)
}

/// The second half of the file, for a client that has the first one.
fn second_half(etag: &str) -> Response {
    half(etag, HALF)
}

/// The second half of the file, announced as the part from `start`.
fn half(etag: &str, start: usize) -> Response {
    let (end, len) = (start + HALF - 1, BYTES.len());
    let range = format!("bytes {start}-{end}/{len}");
    let mut rest = Response::ok(&BYTES[HALF..]).header("Content-Range", &range);
    rest.status = 206;
    tagged(rest, etag)
}

impl Release {
    fn asset(&self) -> String {
        let version_tag = self.tag.strip_prefix("next-").unwrap_or(&self.tag);
        format!("/assets/{version_tag}/{}?signed=1", self.artifact)
    }

    /// The `Range` and `If-Range` of every request for `path`.
    fn ranges(&self, path: &str) -> Vec<Vec<String>> {
        let requests = self.server.requests().into_iter();
        requests
            .filter(|(requested, _)| requested == path)
            .map(|(_, headers)| {
                let headers = headers.lines().map(str::to_ascii_lowercase);
                headers.filter(|line| line.contains("range:")).collect()
            })
            .collect()
    }

    /// The name that the stage gives the installer.
    fn staged(&self) -> String {
        if self.artifact.ends_with(".exe") {
            format!("{}-EVB-setup.exe", &digest_hex(BYTES)[..16])
        } else {
            self.artifact.clone()
        }
    }

    /// Downloads the update and returns the percentages it reported.
    fn fetch(&self) -> (Result<(), Refusal>, Vec<u8>) {
        if self.tag.starts_with("next-") {
            let running = tag(STABLE);
            self.fetch_with(&check(&running))
        } else {
            let running = tag(NATIVE);
            self.fetch_with(&stable(&running))
        }
    }

    fn fetch_with(&self, request: &CheckRequest<'_>) -> (Result<(), Refusal>, Vec<u8>) {
        let updater = self.updater(WIN, UNSIGNED);
        let candidate = available(&updater, request);
        let root = tempfile::tempdir().unwrap();
        let mut progress = Vec::new();
        let result = updater
            .stage(request, &candidate, root.path(), &Signer(""), |percent| {
                progress.extend(percent);
                ControlFlow::Continue(())
            })
            .map(drop);
        let file = root.path().join(self.staged());
        match &result {
            Ok(()) => assert_eq!(fs::read(file).unwrap(), BYTES),
            Err(_) => assert!(!file.exists()),
        }
        assert!(
            !root
                .path()
                .join(format!("{}.partial", self.staged()))
                .exists()
        );
        assert!(
            !root
                .path()
                .join(format!("{}.mirror.partial", self.staged()))
                .exists()
        );
        (result, progress)
    }
}

#[test]
fn a_download_that_falls_silent_continues_where_it_stopped() {
    let release = Release::new(WIN, TAG);
    let asset = release.asset();
    release.server.first(
        &asset,
        [
            tagged(Response::ok(BYTES), "\"a\"").silent_after(HALF),
            // The network is not back at once.
            Response::status(503),
            second_half("\"a\""),
        ],
    );
    let (result, progress) = release.fetch();
    assert_eq!(result, Ok(()));
    assert_eq!((progress[0], progress.last()), (50, Some(&100)));
    assert!(progress.is_sorted(), "{progress:?}");
    let resumed = vec![format!("range: bytes={HALF}-"), "if-range: \"a\"".into()];
    assert_eq!(
        release.ranges(&asset),
        [vec![], resumed.clone(), resumed],
        "the redirect target must be asked for the rest only"
    );
}

#[test]
fn a_download_starts_again_when_the_server_cannot_continue_the_same_file() {
    let old = vec![b'x'; BYTES.len()];
    let whole = || Response::ok(BYTES);
    let elsewhere = half("\"a\"", 0);
    for (before, after, requests) in [
        // The file was replaced, so the server ignores the range.
        (
            tagged(Response::ok(old), "\"a\""),
            vec![tagged(whole(), "\"b\"")],
            2,
        ),
        // Without a strong ETag nobody can tell whether the rest belongs to it.
        (tagged(whole(), "W/\"a\""), vec![whole()], 2),
        (
            tagged(whole(), "\"a\""),
            vec![second_half("\"b\""), whole()],
            3,
        ),
        (tagged(whole(), "\"a\""), vec![elsewhere, whole()], 3),
    ] {
        let release = Release::new(WIN, TAG);
        let asset = release.asset();
        let mut responses = vec![before.silent_after(HALF)];
        responses.extend(after);
        release.server.first(&asset, responses);
        // Anything after the scripted answers is a request too many.
        release.server.set(&asset, Response::status(500));
        assert_eq!(release.fetch().0, Ok(()));
        assert_eq!(release.ranges(&asset).len(), requests);
    }
}

#[test]
fn a_slow_download_that_keeps_moving_is_left_alone() {
    let release = Release::new(WIN, TAG);
    let asset = release.asset();
    // Three seconds in all. The fixture's limit for silence is two.
    let slow = Response::ok(BYTES).slowly(Duration::from_millis(550));
    release.server.set(&asset, slow);
    let (result, progress) = release.fetch();
    assert_eq!(result, Ok(()));
    assert_eq!(release.ranges(&asset).len(), 1);
    assert!(
        !release
            .server
            .requests()
            .iter()
            .any(|(path, _)| path.starts_with("/mirror/") || path.starts_with("/objects/"))
    );
    assert!(progress.is_sorted(), "{progress:?}");
    assert_eq!(progress.last(), Some(&100));
}

#[test]
fn a_slow_stable_download_switches_to_a_fast_mirror() {
    let release = Release::new(WIN, LATER);
    let asset = release.asset();
    let mirrored = release.mirrored(&release.artifact);
    release.server.set(
        &asset,
        Response::ok(BYTES).slowly(Duration::from_millis(550)),
    );
    let started = Instant::now();
    let (result, progress) = release.fetch();
    assert_eq!(result, Ok(()));
    assert_eq!(release.ranges(&mirrored), [Vec::<String>::new()]);
    assert_eq!(release.ranges(&asset).len(), 1);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "expected fast mirror takeover, took {:?}",
        started.elapsed()
    );
    assert!(progress.is_sorted(), "{progress:?}");
    assert_eq!(progress.last(), Some(&100));
}

#[test]
fn a_slow_stable_download_continues_without_losing_bytes_when_the_mirror_is_away() {
    let release = Release::new(WIN, LATER);
    let asset = release.asset();
    let mirrored = release.mirrored(&release.artifact);
    release.server.set(
        &asset,
        Response::ok(BYTES).slowly(Duration::from_millis(550)),
    );
    release.server.set(&mirrored, Response::status(503));
    let (result, progress) = release.fetch();
    assert_eq!(result, Ok(()));
    assert_eq!(release.ranges(&asset).len(), 1);
    assert_eq!(release.ranges(&mirrored).len(), 1);
    assert!(progress.is_sorted(), "{progress:?}");
    assert_eq!(progress.last(), Some(&100));
}

#[test]
fn a_slow_stable_download_continues_when_the_mirror_answers_wrongly_or_is_no_faster() {
    for (mirror, expected_progress) in [
        (
            Response::ok(vec![0; BYTES.len()]),
            vec![16, 100, 33, 50, 66, 83, 100],
        ),
        (
            Response::ok(vec![0; BYTES.len() - 1]),
            vec![16, 33, 50, 66, 83, 100],
        ),
        (
            Response::ok(BYTES).slowly(Duration::from_millis(550)),
            vec![16, 33, 50, 66, 83, 100],
        ),
    ] {
        let release = Release::new(WIN, LATER);
        let asset = release.asset();
        let mirrored = release.mirrored(&release.artifact);
        release.server.set(
            &asset,
            Response::ok(BYTES).slowly(Duration::from_millis(550)),
        );
        release.server.set(&mirrored, mirror);
        let (result, progress) = release.fetch();
        assert_eq!(result, Ok(()));
        assert_eq!(release.ranges(&asset).len(), 1);
        assert_eq!(release.ranges(&mirrored).len(), 1);
        assert_eq!(progress, expected_progress);
    }
}

#[test]
fn a_mirror_that_slows_down_after_proving_fast_returns_to_the_first_source() {
    let release = Release::new(WIN, LATER);
    let asset = release.asset();
    let mirrored = release.mirrored(&release.artifact);
    release.server.set(
        &asset,
        Response::ok(BYTES).slowly(Duration::from_millis(550)),
    );
    release.server.set(
        &mirrored,
        Response::ok(BYTES)
            .slowly(Duration::from_millis(250))
            .then_slowly(8, Duration::from_millis(1400)),
    );
    let started = Instant::now();
    let (result, progress) = release.fetch();
    assert_eq!(result, Ok(()));
    assert_eq!(release.ranges(&asset).len(), 1);
    assert_eq!(release.ranges(&mirrored).len(), 1);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "expected return to primary instead of finishing on slow mirror, took {:?}",
        started.elapsed()
    );
    assert_eq!(progress.last(), Some(&100));
}

#[test]
fn progress_resets_when_a_late_failing_mirror_returns_to_the_first_source() {
    let release = Release::new(WIN, LATER);
    let asset = release.asset();
    let mirrored = release.mirrored(&release.artifact);
    release.server.set(
        &asset,
        Response::ok(BYTES).slowly(Duration::from_millis(550)),
    );
    release.server.set(
        &mirrored,
        Response::ok(&BYTES[..HALF]).without_content_length(),
    );
    let (result, progress) = release.fetch();
    assert_eq!(result, Ok(()));
    assert_eq!(release.ranges(&asset).len(), 1);
    assert_eq!(release.ranges(&mirrored).len(), 1);
    assert_eq!(progress, [16, 50, 33, 50, 66, 83, 100]);
}

#[test]
fn a_slow_first_source_that_later_dies_still_falls_back_to_a_slower_mirror() {
    let release = Release::new(WIN, LATER);
    let asset = release.asset();
    let mirrored = release.mirrored(&release.artifact);
    release.server.first(
        &asset,
        [Response::ok(BYTES)
            .silent_after(8)
            .slowly(Duration::from_millis(550))],
    );
    release.server.set(&asset, Response::status(503));
    release.server.set(
        &mirrored,
        Response::ok(BYTES).slowly(Duration::from_millis(650)),
    );
    let (result, progress) = release.fetch();
    assert_eq!(result, Ok(()));
    assert_eq!(release.ranges(&mirrored).len(), 2);
    assert!(progress.is_sorted(), "{progress:?}");
    assert_eq!(progress.last(), Some(&100));
}

#[test]
fn a_clean_early_close_continues_with_a_strong_etag_and_restarts_without_one() {
    let release = Release::new(WIN, TAG);
    let asset = release.asset();
    release.server.first(
        &asset,
        [
            tagged(
                Response::ok(&BYTES[..HALF]).without_content_length(),
                "\"a\"",
            ),
            second_half("\"a\""),
        ],
    );
    release.server.set(&asset, Response::status(500));
    let (result, progress) = release.fetch();
    assert_eq!(result, Ok(()));
    assert_eq!(
        release.ranges(&asset),
        [
            vec![],
            vec![format!("range: bytes={HALF}-"), "if-range: \"a\"".into()],
        ]
    );
    assert!(progress.is_sorted(), "{progress:?}");
    assert_eq!(progress.last(), Some(&100));

    let release = Release::new(WIN, TAG);
    let asset = release.asset();
    release.server.first(
        &asset,
        [
            Response::ok(&BYTES[..HALF]).without_content_length(),
            Response::ok(BYTES),
        ],
    );
    release.server.set(&asset, Response::status(500));
    let (result, progress) = release.fetch();
    assert_eq!(result, Ok(()));
    assert_eq!(
        release.ranges(&asset),
        [Vec::<String>::new(), Vec::<String>::new()]
    );
    assert!(progress.is_sorted(), "{progress:?}");
    assert_eq!(progress.last(), Some(&100));

    // A declared wrong length and too many bytes without Content-Length stay refusals.
    for bad in [
        Response::ok(&BYTES[..HALF]),
        Response::ok(vec![0; BYTES.len() + 1]).without_content_length(),
    ] {
        let release = Release::new(WIN, TAG);
        let asset = release.asset();
        release.server.set(&asset, bad);
        assert!(matches!(release.fetch().0, Err(Refusal::Integrity(_))));
        assert_eq!(release.ranges(&asset).len(), 1);
    }
}

#[test]
fn a_stalled_end_after_the_last_byte_finishes_without_asking_again() {
    let release = Release::new(WIN, TAG);
    let asset = release.asset();
    release.server.first(
        &asset,
        [tagged(
            Response::ok(BYTES)
                .without_content_length()
                .silent_after(BYTES.len()),
            "\"a\"",
        )],
    );
    release.server.set(&asset, Response::status(416));
    let (result, progress) = release.fetch();
    assert_eq!(result, Ok(()));
    assert_eq!(release.ranges(&asset).len(), 1);
    assert_eq!(progress.last(), Some(&100));

    // Extra bytes arriving after the expected length without Content-Length are still refused.
    let release = Release::new(WIN, TAG);
    let asset = release.asset();
    let mut oversized = BYTES.to_vec();
    oversized.push(b'!');
    release.server.set(
        &asset,
        Response::ok(oversized)
            .without_content_length()
            .slowly(Duration::from_millis(10)),
    );
    assert!(matches!(release.fetch().0, Err(Refusal::Integrity(_))));
    assert_eq!(release.ranges(&asset).len(), 1);
}

#[test]
fn cancelling_during_the_mirror_try_aborts_promptly_and_cleans_up() {
    // Cancel via close() while the mirror is silent.
    let release = Release::new(WIN, LATER);
    let asset = release.asset();
    let mirrored = release.mirrored(&release.artifact);
    release.server.set(
        &asset,
        Response::ok(BYTES).slowly(Duration::from_millis(550)),
    );
    release
        .server
        .set(&mirrored, Response::ok(BYTES).silent_after(0));
    let updater = release.updater(WIN, UNSIGNED);
    let running = tag(NATIVE);
    let request = stable(&running);
    let candidate = available(&updater, &request);
    let root = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let (result, saw_mirror, elapsed) = thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < deadline {
                if release
                    .server
                    .requests()
                    .iter()
                    .any(|(path, _)| path == &mirrored)
                {
                    let at = Instant::now();
                    cancelled.store(true, Ordering::Release);
                    updater.close();
                    return (true, at);
                }
                thread::sleep(Duration::from_millis(10));
            }
            (false, Instant::now())
        });
        let result = updater
            .stage(&request, &candidate, root.path(), &Signer(""), |_| {
                if cancelled.load(Ordering::Acquire) {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .map(drop);
        let finished = Instant::now();
        let (saw_mirror, at) = watcher.join().unwrap();
        (result, saw_mirror, finished.saturating_duration_since(at))
    });
    assert!(saw_mirror, "expected download to try the mirror");
    assert_eq!(result, Err(Refusal::Cancelled));
    assert!(
        elapsed < Duration::from_millis(500),
        "cancel during mirror try took {elapsed:?}"
    );
    assert!(
        !root
            .path()
            .join(format!("{}.partial", release.staged()))
            .exists()
    );
    assert!(
        !root
            .path()
            .join(format!("{}.mirror.partial", release.staged()))
            .exists()
    );
    assert!(!root.path().join(release.staged()).exists());

    // Cancel on a chunk while the mirror is streaming.
    let release = Release::new(WIN, LATER);
    let asset = release.asset();
    let mirrored = release.mirrored(&release.artifact);
    release.server.set(
        &asset,
        Response::ok(BYTES).slowly(Duration::from_millis(550)),
    );
    release.server.set(
        &mirrored,
        Response::ok(BYTES).slowly(Duration::from_millis(50)),
    );
    let updater = release.updater(WIN, UNSIGNED);
    let running = tag(NATIVE);
    let request = stable(&running);
    let candidate = available(&updater, &request);
    let root = tempfile::tempdir().unwrap();
    let result = updater
        .stage(&request, &candidate, root.path(), &Signer(""), |_| {
            if release
                .server
                .requests()
                .iter()
                .any(|(path, _)| path == &mirrored)
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .map(drop);
    assert_eq!(result, Err(Refusal::Cancelled));
    assert_eq!(release.ranges(&mirrored).len(), 1);
    assert!(
        !root
            .path()
            .join(format!("{}.partial", release.staged()))
            .exists()
    );
    assert!(
        !root
            .path()
            .join(format!("{}.mirror.partial", release.staged()))
            .exists()
    );
    assert!(!root.path().join(release.staged()).exists());
}

#[test]
fn a_download_that_stays_silent_is_given_up_and_the_mirror_takes_over() {
    let silent = || tagged(Response::ok(BYTES), "\"a\"").silent_after(HALF);
    let release = Release::new(WIN, TAG);
    let asset = release.asset();
    release.server.first(&asset, [silent()]);
    release.server.set(&asset, Response::status(503));
    assert!(matches!(release.fetch().0, Err(Refusal::Unavailable(_))));
    assert_eq!(release.ranges(&asset).len(), 4);

    let release = Release::new(WIN, LATER);
    let asset = release.asset();
    release.server.first(&asset, [silent()]);
    release.server.set(&asset, Response::status(503));
    let updater = release.updater(WIN, UNSIGNED);
    let running = tag(NATIVE);
    let root = tempfile::tempdir().unwrap();
    staged(&updater, &stable(&running), root.path(), "").unwrap();
    let mirrored = release.mirrored(&release.artifact);
    assert_eq!(release.ranges(&mirrored), [Vec::<String>::new()]);
}

#[test]
fn cancelling_mid_download_aborts_transfer_and_removes_partial() {
    let mut release = Release::new(WIN, TAG);
    // Large enough (2 MiB) that a single TLS read chunk is < 1%, proving
    // cancellation is checked on every read chunk even before a percent tick.
    let payload = vec![0x5a_u8; 2 * 1024 * 1024];
    let digest512 = STANDARD.encode(Sha512::digest(&payload));
    let version = &TAG[1..];
    let feed = format!(
        "version: {version}\nfiles:\n  - url: {}\n    sha512: {digest512}\n    size: {}\npath: {}\nsha512: {digest512}\nreleaseDate: '2026-12-20T00:00:00.000Z'\n",
        release.artifact,
        payload.len(),
        release.artifact,
    );
    release.replace_feed(feed);
    release.record["assets"][1]["size"] = json!(payload.len());
    release.record["assets"][1]["digest"] = json!(format!("sha256:{}", digest_hex(&payload)));
    release.publish();
    let asset_path = format!("/assets/{TAG}/{}?signed=1", release.artifact);
    release.server.set(&asset_path, Response::ok(payload));

    let updater = release.updater(WIN, UNSIGNED);
    let running = tag(STABLE);
    let request = check(&running);
    let candidate = available(&updater, &request);
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let partial = dir.join(format!("{}.partial", release.staged()));

    let mut calls = 0_usize;
    let mut percents = Vec::new();
    let result = updater.stage(&request, &candidate, dir, &Signer(""), |tick| {
        calls += 1;
        if let Some(p) = tick {
            percents.push(p);
        }
        // Let the download start and read at least one chunk, then cancel before
        // reading the remaining megabytes.
        if calls >= 5 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    assert_eq!(
        result.err(),
        Some(Refusal::Cancelled),
        "expected Refusal::Cancelled"
    );
    assert!(
        percents.last().copied().unwrap_or(0) < 100,
        "cancelled transfer must stop well before 100%: {percents:?}"
    );
    assert!(!partial.exists(), ".partial file must be removed on cancel");
    assert!(!dir.join("stage.json").exists());
    assert!(!dir.join(release.staged()).exists());
}

/// The version of the native app that replaces Electron, and one after it.
const NATIVE: &str = "v0.1.638";
const LATER: &str = "v0.1.639";

fn stable(running: &ReleaseTag) -> CheckRequest<'_> {
    CheckRequest {
        channel: Channel::Stable,
        ..check(running)
    }
}

fn staged(
    updater: &Updater,
    request: &CheckRequest<'_>,
    dir: &Path,
    signer: &'static str,
) -> Result<(), Refusal> {
    let candidate = available(updater, request);
    updater
        .stage(request, &candidate, dir, &Signer(signer), |_| {
            ControlFlow::Continue(())
        })
        .map(drop)
}

#[test]
fn stable_reads_the_electron_feed_of_each_target_from_github() {
    for (target, policy, signer, query) in [
        (WIN, UNSIGNED, "", "os=windows&arch=x64"),
        (ARM, SIGNED, "Example", "os=windows&arch=arm64"),
        (MAC, APPLE, "TEST000001", "os=macos&arch=arm64"),
    ] {
        let release = Release::new(target, LATER);
        let updater = release.updater(target, policy);
        let running = tag(NATIVE);
        let root = tempfile::tempdir().unwrap();
        staged(&updater, &stable(&running), root.path(), signer).unwrap();
        drop(
            updater
                .recheck(&stable(&running), root.path(), &Signer(signer))
                .unwrap(),
        );
        assert!(
            release
                .server
                .requests()
                .iter()
                .all(|(path, _)| !path.starts_with("/mirror/") && !path.starts_with(NEXT))
        );
        assert_eq!(release.server.requests()[0].0, format!("{LATEST}?{query}"));
        // Neither the version that runs nor an older one is offered.
        for running in [tag(LATER), tag("v0.1.640")] {
            assert!(matches!(
                updater.check(&stable(&running)),
                Ok(Selection::UpToDate { .. })
            ));
        }
    }
}

#[test]
fn stable_uses_the_mirror_only_while_github_cannot_be_reached() {
    for (target, policy, signer) in [(WIN, UNSIGNED, ""), (MAC, APPLE, "TEST000001")] {
        let release = Release::new(target, LATER);
        let updater = release.updater(target, policy);
        let running = tag(NATIVE);
        let request = stable(&running);
        let root = tempfile::tempdir().unwrap();
        release.block_github(503);
        staged(&updater, &request, root.path(), signer).unwrap();
        drop(
            updater
                .recheck(&request, root.path(), &Signer(signer))
                .unwrap(),
        );
        // The mirror cannot vouch for its own bytes.
        Updater::discard(root.path()).unwrap();
        release.server.set(
            &release.mirrored(&release.artifact),
            Response::ok(vec![0; BYTES.len()]),
        );
        assert!(matches!(
            staged(&updater, &request, root.path(), signer),
            Err(Refusal::Integrity(_))
        ));
        assert!(!root.path().join("stage.json").exists());
        release.server.set(
            &release.mirrored(&release.metadata),
            Response::ok(vec![b' '; release.feed.len()]),
        );
        assert!(matches!(updater.check(&request), Err(Refusal::Metadata(_))));
        // Without relayed digests nothing vouches for the bytes.
        landing(&release.server, LATEST, LATER);
        assert!(matches!(
            updater.check(&request),
            Err(Refusal::Unavailable(_))
        ));
    }
}

#[test]
fn an_answer_from_github_is_never_replaced_by_the_mirror() {
    let mut release = Release::new(WIN, LATER);
    let updater = release.updater(WIN, UNSIGNED);
    let running = tag(NATIVE);
    let request = stable(&running);
    release.server.set(
        &release.download(&release.metadata),
        Response::ok(vec![b' '; release.feed.len()]),
    );
    assert!(matches!(updater.check(&request), Err(Refusal::Metadata(_))));
    release
        .server
        .set(&format!("{REST}/{LATER}"), Response::status(404));
    assert!(matches!(updater.check(&request), Err(Refusal::Metadata(_))));
    release.record["draft"] = json!(true);
    release.publish();
    assert!(matches!(updater.check(&request), Err(Refusal::Metadata(_))));
    assert!(
        release
            .server
            .requests()
            .iter()
            .all(|(path, _)| !path.starts_with("/mirror/"))
    );
}

/// How the website says that a feed has no release.
fn none_eligible() -> Response {
    Response::status(503).header("x-evb-release-catalog", "none-eligible")
}

#[test]
fn stable_obeys_percentage_and_withdrawal_on_the_mirror_path_too() {
    let release = Release::new(WIN, LATER);
    let updater = release.updater(WIN, UNSIGNED);
    let running = tag(NATIVE);
    let request = stable(&running);
    let root = tempfile::tempdir().unwrap();
    let handoff = || {
        updater
            .recheck(&request, root.path(), &Signer(""))
            .map(drop)
    };
    let withdrawn = none_eligible();
    release.block_github(503);

    // Outside the percentage Landing names the release that already runs.
    landing(&release.server, LATEST, NATIVE);
    assert!(matches!(
        updater.check(&request),
        Ok(Selection::UpToDate { .. })
    ));
    release.select();
    staged(&updater, &request, root.path(), "").unwrap();
    // An outage of the website is no withdrawal and keeps the download.
    release.server.set(LATEST, Response::status(503));
    assert_eq!(handoff().unwrap_err().disposition(), Disposition::Retry);
    assert!(root.path().join("stage.json").exists());
    release.server.set(LATEST, withdrawn.clone());
    assert!(matches!(handoff(), Err(Refusal::Withdrawn { .. })));
    assert!(!root.path().join("stage.json").exists());
    release.select();
    staged(&updater, &request, root.path(), "").unwrap();
    landing(&release.server, LATEST, NATIVE);
    assert!(matches!(handoff(), Err(Refusal::Withdrawn { .. })));
    release.server.set(LATEST, withdrawn);
    assert!(matches!(
        updater.check(&request),
        Ok(Selection::UpToDate { latest: None, .. })
    ));
}

/// The last Next asks for EVB Viewer's own release, but takes only one that
/// carries the native app.
#[test]
fn a_successor_is_offered_only_from_a_release_marked_as_native() {
    for (target, policy, signer) in [
        (WIN, UNSIGNED, ""),
        (ARM, SIGNED, "Example"),
        (MAC, APPLE, "TEST000001"),
    ] {
        let mut release = Release::new(target, LATER);
        let updater = Updater::fixture(FixtureConfig {
            channel: Channel::Stable,
            native_only: true,
            ..config(&release.server, target, policy)
        })
        .unwrap();
        // A Next user has no EVB Viewer version to compare with.
        let running = tag("v0.0.0");
        let request = stable(&running);
        let root = tempfile::tempdir().unwrap();
        // The Electron release on the same feed.
        assert!(matches!(
            updater.check(&request),
            Ok(Selection::NoFeed { .. })
        ));

        let name = "evb-viewer-native.json";
        let url = format!("{}{}", release.server.origin, release.download(name));
        let marker = json!({
            "name": name, "size": 2, "state": "uploaded",
            "digest": format!("sha256:{}", digest_hex(b"{}")),
            "browser_download_url": url,
        });
        release.record["assets"]
            .as_array_mut()
            .unwrap()
            .push(marker);
        release.publish();
        staged(&updater, &request, root.path(), signer).unwrap();
        drop(
            updater
                .recheck(&request, root.path(), &Signer(signer))
                .unwrap(),
        );

        // The mirror's answer does not say which app the release has.
        release.block_github(503);
        assert!(matches!(
            updater.check(&request),
            Err(Refusal::Unavailable(_))
        ));
        assert!(matches!(
            updater.recheck(&request, root.path(), &Signer(signer)),
            Err(Refusal::Unavailable(_))
        ));
        assert!(root.path().join("stage.json").exists());
    }
}

/// The way back. Electron's own feed lists its DMG and block map sizes, and
/// names the oldest system it supports. Compare versions only within one OS.
#[test]
fn a_higher_electron_release_on_the_same_feed_is_accepted() {
    for (target, policy, signer) in [
        (WIN, UNSIGNED, ""),
        (ARM, UNSIGNED, ""),
        (MAC, APPLE, "TEST000001"),
    ] {
        let mut release = Release::new(target, LATER);
        let digest = STANDARD.encode(Sha512::digest(BYTES));
        let mut feed = release.feed.replace(
            &format!("    size: {}\n", BYTES.len()),
            &format!("    size: {}\n    blockMapSize: 9\n", BYTES.len()),
        );
        assert_ne!(feed, release.feed);
        if target == MAC {
            let dmg = release.artifact.replace(".zip", ".dmg");
            feed = feed.replace(
                "path: ",
                &format!("  - url: {dmg}\n    sha512: {digest}\n    size: 7\npath: "),
            );
        }
        if target == MAC && cfg!(target_os = "macos") {
            feed.push_str("minimumSystemVersion: 23.0.0\n");
        } else if target.os == Os::Windows && cfg!(windows) {
            feed.push_str("minimumSystemVersion: 10.0.17134\n");
        }
        release.replace_feed(feed);
        let updater = release.updater(target, policy);
        let root = tempfile::tempdir().unwrap();
        staged(&updater, &stable(&tag(NATIVE)), root.path(), signer).unwrap();
    }
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn a_release_for_a_newer_system_is_no_update_and_no_error() {
    let (target, policy) = if cfg!(windows) {
        (WIN, UNSIGNED)
    } else {
        (MAC, APPLE)
    };
    let mut release = Release::new(target, LATER);
    let feed = format!("{}minimumSystemVersion: 999.0.0\n", release.feed);
    release.replace_feed(feed);
    let selection = release
        .updater(target, policy)
        .check(&stable(&tag(NATIVE)))
        .unwrap();
    assert!(matches!(
        selection,
        Selection::UpToDate { latest: None, .. }
    ));
}

const VIEWER_APPLE: PublisherPolicy = PublisherPolicy::MacDeveloperId {
    team_id: "TEST000001",
    bundle_id: "com.evb.viewer",
};

#[test]
fn native_nightly_choice_survives_stable_without_allowing_a_downgrade() {
    let nightly = Release::for_product(MAC, "v0.2.2-nightly.20261226.1", true);
    let release = Release::on(nightly.server, MAC, "v0.2.1", false);
    landing(&release.server, NATIVE_MAC, &nightly.tag);
    let updater = release.updater(MAC, VIEWER_APPLE);
    let running = tag("v0.2.1");
    let request = CheckRequest {
        native_nightly: Some(true),
        ..stable(&running)
    };
    assert_eq!(
        available(&updater, &request).tag,
        tag("v0.2.2-nightly.20261226.1")
    );
    let dir = tempfile::tempdir().unwrap();
    staged(&updater, &request, dir.path(), "TEST000001").unwrap();
    assert_eq!(
        updater
            .recheck(&request, dir.path(), &Signer("TEST000001"))
            .unwrap()
            .tag(),
        &tag("v0.2.2-nightly.20261226.1")
    );
    let newer = tag("v0.2.2");
    assert!(matches!(
        updater.check(&CheckRequest {
            running: &newer,
            ..request
        }),
        Ok(Selection::UpToDate { .. })
    ));
    let installed = tag("v0.2.2-nightly.20261226.1");
    let off = CheckRequest {
        running: &installed,
        native_nightly: Some(false),
        ..request
    };
    assert!(matches!(
        updater.check(&off),
        Ok(Selection::UpToDate { .. })
    ));
    assert!(!off.accepts(&tag("v0.2.3-nightly.20261226.1")));
    let later = Release::on(release.server, MAC, "v0.2.2", false);
    assert_eq!(
        available(&later.updater(MAC, VIEWER_APPLE), &off).tag,
        newer
    );
}

#[test]
fn native_nightly_still_updates_when_stable_is_down() {
    let release = Release::for_product(MAC, "v0.2.1-nightly.20261226.10", true);
    release.server.set(LATEST, Response::status(502));
    let updater = release.updater(MAC, VIEWER_APPLE);
    let running = tag("v0.2.1-nightly.20261226.9");
    let request = stable(&running);
    let dir = tempfile::tempdir().unwrap();
    staged(&updater, &request, dir.path(), "TEST000001").unwrap();
    let recheck = || updater.recheck(&request, dir.path(), &Signer("TEST000001"));
    release.server.set(NATIVE_MAC, none_eligible());
    assert!(matches!(recheck(), Err(Refusal::Unavailable(_))));
    landing(&release.server, NATIVE_MAC, &release.tag);
    let stage = recheck().unwrap();
    assert_eq!(stage.tag(), &tag("v0.2.1-nightly.20261226.10"));
    assert!(matches!(
        updater.check(&stable(&tag("v0.2.0"))),
        Err(Refusal::Unavailable(_))
    ));
}

fn stable_survives_a_newer_nightly_without_a_usable_target(nightly: Release) {
    let release = Release::on(nightly.server, MAC, "v0.2.1", false);
    let updater = release.updater(MAC, VIEWER_APPLE);
    let running = tag("v0.2.1-nightly.20261226.9");
    let request = stable(&running);
    assert_eq!(available(&updater, &request).tag, tag("v0.2.1"));
    let dir = tempfile::tempdir().unwrap();
    staged(&updater, &request, dir.path(), "TEST000001").unwrap();
    release.server.set(LATEST, Response::status(503));
    let recheck = || updater.recheck(&request, dir.path(), &Signer("TEST000001"));
    assert!(matches!(recheck(), Err(Refusal::Unavailable(_))));
    release.select();
    assert_eq!(recheck().unwrap().tag(), &tag("v0.2.1"));
}

#[test]
fn native_nightly_missing_the_target_does_not_displace_stable() {
    let mut nightly = Release::for_product(MAC, "v0.2.2-nightly.20261226.1", true);
    nightly.record["assets"] = json!([]);
    nightly.publish();
    stable_survives_a_newer_nightly_without_a_usable_target(nightly);
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn native_nightly_requiring_a_newer_system_does_not_displace_stable() {
    let mut nightly = Release::for_product(MAC, "v0.2.2-nightly.20261226.1", true);
    nightly.replace_feed(format!("{}minimumSystemVersion: 999.0.0\n", nightly.feed));
    stable_survives_a_newer_nightly_without_a_usable_target(nightly);
}

#[test]
fn native_nightly_does_not_treat_inconsistent_sizes_as_incompatible() {
    let mut nightly = Release::for_product(MAC, "v0.2.2-nightly.20261226.1", true);
    nightly.replace_feed(format!("{}minimumSystemVersion: 999.0.0\n", nightly.feed));
    nightly.record["assets"][1]["size"] = json!(BYTES.len() + 1);
    nightly.publish();
    let release = Release::on(nightly.server, MAC, "v0.2.1", false);
    let updater = release.updater(MAC, VIEWER_APPLE);
    let running = tag("v0.2.1-nightly.20261226.9");
    assert!(matches!(
        updater.check(&stable(&running)),
        Err(Refusal::Metadata(_))
    ));
}

#[test]
fn native_nightly_can_return_to_a_newer_stable_when_its_route_is_missing() {
    let release = Release::new(MAC, "v0.2.1");
    release.server.set(NATIVE_MAC, Response::status(404));
    let updater = release.updater(MAC, VIEWER_APPLE);
    let running = tag("v0.2.1-nightly.20261226.9");
    let request = stable(&running);
    assert_eq!(available(&updater, &request).tag, tag("v0.2.1"));
    let dir = tempfile::tempdir().unwrap();
    staged(&updater, &request, dir.path(), "TEST000001").unwrap();
    let stage = updater
        .recheck(&request, dir.path(), &Signer("TEST000001"))
        .unwrap();
    assert_eq!(stage.tag(), &tag("v0.2.1"));
}

#[test]
fn native_nightly_outage_keeps_the_staged_update_when_stable_is_older() {
    let release = Release::for_product(MAC, "v0.2.1-nightly.20261226.10", true);
    let updater = release.updater(MAC, VIEWER_APPLE);
    let running = tag("v0.2.1-nightly.20261226.9");
    let request = stable(&running);
    let dir = tempfile::tempdir().unwrap();
    staged(&updater, &request, dir.path(), "TEST000001").unwrap();
    let recheck = || updater.recheck(&request, dir.path(), &Signer("TEST000001"));
    release.server.set(NATIVE_MAC, Response::status(502));
    assert!(matches!(recheck(), Err(Refusal::Unavailable(_))));
    landing(&release.server, NATIVE_MAC, &release.tag);
    assert_eq!(recheck().unwrap().tag(), &tag("v0.2.1-nightly.20261226.10"));
}

#[test]
fn native_nightly_rechecks_both_feeds_and_yields_to_stable() {
    let running = tag("v0.2.1-nightly.20261226.9");
    let request = CheckRequest {
        cohort: Some(COHORT),
        ..stable(&running)
    };
    let release = Release::for_product(MAC, "v0.2.1-nightly.20261226.10", true);
    let updater = release.updater(MAC, VIEWER_APPLE);
    let candidate = available(&updater, &request);
    let requests = release.server.requests();
    assert!(requests.iter().any(|(path, _)| path == NATIVE_MAC));
    for (path, headers) in requests {
        let cookie = headers
            .to_ascii_lowercase()
            .contains(&format!("cookie: evb_release_cohort={COHORT}"));
        assert_eq!(cookie, path == format!("{LATEST}?os=macos&arch=arm64"));
    }
    assert_eq!(
        candidate.artifact_name(),
        "EVB-Viewer-0.2.1-nightly.20261226.10-arm64.zip"
    );
    let dir = tempfile::tempdir().unwrap();
    staged(&updater, &request, dir.path(), "TEST000001").unwrap();
    let recheck = || updater.recheck(&request, dir.path(), &Signer("TEST000001"));
    assert_eq!(recheck().unwrap().tag(), &candidate.tag);
    let final_release = Release::on(release.server, MAC, "v0.2.1", false);
    assert!(matches!(recheck(), Err(Refusal::Superseded { .. })));

    landing(&final_release.server, NATIVE_MAC, &release.tag);
    let updater = final_release.updater(MAC, VIEWER_APPLE);
    assert_eq!(available(&updater, &request).tag, tag("v0.2.1"));
    final_release.server.set(NATIVE_MAC, none_eligible());
    assert_eq!(available(&updater, &request).tag, tag("v0.2.1"));
    landing(&final_release.server, LATEST, "v0.2.0");
    assert!(matches!(
        updater.check(&request),
        Ok(Selection::UpToDate { .. })
    ));
    for foreign in [TAG, "next-v0.2.1-nightly.20261226.11", "native-v0.2.1"] {
        landing(&final_release.server, NATIVE_MAC, foreign);
        assert!(updater.check(&request).is_err(), "{foreign}");
    }
    // An ordinary Stable build never requests this endpoint.
    assert!(matches!(
        updater.check(&stable(&tag("v0.2.0"))),
        Ok(Selection::UpToDate { .. })
    ));
}

#[test]
fn a_stable_app_takes_no_next_release() {
    let release = Release::new(WIN, LATER);
    let updater = release.updater(WIN, UNSIGNED);
    let running = tag(NATIVE);
    for foreign in [TAG, "next-v0.1.639-nightly.20261225.1", "next-v0.1.639"] {
        landing(&release.server, LATEST, foreign);
        assert!(updater.check(&stable(&running)).is_err(), "{foreign}");
    }
    assert!(matches!(
        updater.check(&check(&running)),
        Err(Refusal::UnsupportedTarget(_))
    ));
}

#[cfg(unix)]
#[test]
fn staging_links_neither_redirect_the_lock_nor_touch_external_data() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("stage");
    fs::create_dir(&dir).unwrap();
    let outside = root.path().join("outside");
    symlink(&outside, dir.join(".lock")).unwrap();
    assert!(matches!(Updater::discard(&dir), Err(Refusal::Storage(_))));
    assert!(!outside.exists());
    fs::remove_file(dir.join(".lock")).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep"), b"untouched").unwrap();
    symlink(&outside, dir.join("scratch")).unwrap();
    symlink(outside.join("keep"), dir.join("stage.json")).unwrap();
    Updater::discard(&dir).unwrap();
    assert_eq!(fs::read(outside.join("keep")).unwrap(), b"untouched");
    assert!(!dir.join("scratch").exists() && !dir.join("stage.json").exists());
}

/// Beside the update file there is an image, which only some feeds list.
fn with_image(version_tag: &str, listed: bool) -> (Release, String) {
    let mut release = Release::new(MAC, version_tag);
    let image = release.artifact.replace(".zip", ".dmg");
    let download = release.download(&image);
    release.server.set(&download, Response::ok(BYTES));
    let asset = json!({
        "name": image, "size": BYTES.len(), "state": "uploaded",
        "digest": format!("sha256:{}", digest_hex(BYTES)),
        "browser_download_url": format!("{}{download}", release.server.origin),
    });
    release.record["assets"].as_array_mut().unwrap().push(asset);
    if listed {
        let entry = format!(
            "  - url: {image}\n    sha512: {}\n    size: {}\npath:",
            STANDARD.encode(Sha512::digest(BYTES)),
            BYTES.len()
        );
        let feed = release.feed.replacen("path:", &entry, 1);
        release.replace_feed(feed);
    } else {
        release.publish();
    }
    (release, image)
}

#[test]
fn the_image_of_a_release_passes_the_same_checks_as_its_update_file() {
    for (version, listed) in [(TAG, false), (TAG, true), (LATER, true)] {
        let (release, image) = with_image(version, listed);
        let updater = release.updater(MAC, APPLE).for_disk_image();
        let running = tag(STABLE);
        let request = CheckRequest {
            channel: tag(version).channel(),
            ..check(&running)
        };
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let candidate = available(&updater, &request);
        assert_eq!(candidate.artifact_name(), image);
        staged(&updater, &request, dir, "TEST000001").unwrap();
        let signer = Signer("TEST000001");
        let stage = updater.recheck(&request, dir, &signer).unwrap();
        assert_eq!(stage.artifact_path(), dir.join(&image));
        drop(stage);
        // The app's own update never takes it for its file, nor the reverse.
        let own = release.updater(MAC, APPLE);
        assert!(matches!(
            own.recheck(&request, dir, &signer),
            Err(Refusal::Integrity(_))
        ));
        assert!(
            own.stage(&request, &candidate, dir, &signer, |_| {
                ControlFlow::Continue(())
            })
            .is_err()
        );

        staged(&updater, &request, dir, "TEST000001").unwrap();
        assert!(Updater::discard_installed(dir, &running).unwrap());
        assert!(dir.join(&image).exists());
        let other = match tag(version).channel() {
            Channel::Stable => "v9.0.0-nightly.20990101.1",
            Channel::Nightly => "v9.0.0",
        };
        assert!(Updater::discard_installed(dir, &tag(other)).unwrap());
        assert!(dir.join(&image).exists(), "another app says nothing");
        assert!(!Updater::discard_installed(dir, &tag(version)).unwrap());
        assert!(!dir.join(&image).exists() && !dir.join("stage.json").exists());

        // Another publisher, and other bytes.
        assert!(matches!(
            staged(&updater, &request, dir, "OTHER"),
            Err(Refusal::Publisher(_))
        ));
        let download = release.download(&image);
        let other = Response::ok(vec![0; BYTES.len()]);
        release.server.set(&download, other);
        assert!(matches!(
            staged(&updater, &request, dir, "TEST000001"),
            Err(Refusal::Integrity(_))
        ));
        assert!(!dir.join(&image).exists());
    }
}

#[test]
fn an_image_that_the_release_does_not_vouch_for_is_not_offered() {
    let running = tag(STABLE);
    let request = check(&running);
    let release = Release::new(MAC, TAG);
    let updater = release.updater(MAC, APPLE).for_disk_image();
    assert!(matches!(
        updater.check(&request),
        Ok(Selection::NoFeed { .. })
    ));

    // The feed and GitHub do not agree about it.
    let (mut release, _) = with_image(TAG, true);
    let updater = release.updater(MAC, APPLE).for_disk_image();
    let size = json!(BYTES.len() + 1);
    release.record["assets"][2]["size"] = size;
    release.publish();
    assert!(matches!(updater.check(&request), Err(Refusal::Metadata(_))));
    let (release, image) = with_image(TAG, true);
    let updater = release.updater(MAC, APPLE).for_disk_image();
    let digest = STANDARD.encode(Sha512::digest(b"other"));
    let (before, after) = release.feed.split_once(&image).unwrap();
    let start = after.find("sha512: ").unwrap() + 8;
    let end = start + after[start..].find('\n').unwrap();
    let feed = format!(
        "{before}{image}{}{digest}{}",
        &after[..start],
        &after[end..]
    );
    let mut release = release;
    release.replace_feed(feed);
    let root = tempfile::tempdir().unwrap();
    assert!(matches!(
        staged(&updater, &request, root.path(), "TEST000001"),
        Err(Refusal::Integrity(_))
    ));

    // The website relays update files only, so without GitHub there is none.
    let (release, _) = with_image(LATER, true);
    let updater = release.updater(MAC, APPLE).for_disk_image();
    release.block_github(503);
    assert!(matches!(
        updater.check(&stable(&running)),
        Err(Refusal::Unavailable(_))
    ));

    // Only the Mac has one.
    let release = Release::new(WIN, TAG);
    let updater = release.updater(WIN, UNSIGNED).for_disk_image();
    assert!(matches!(
        updater.check(&request),
        Err(Refusal::UnsupportedTarget(_))
    ));
}

/// The update of `Release::new(WIN, LATER)` that `updater` offers, and an empty stage.
fn offer(release: &Release) -> (Updater, Candidate, tempfile::TempDir) {
    let updater = release.updater(WIN, UNSIGNED);
    let candidate = available(&updater, &stable(&tag(NATIVE)));
    (updater, candidate, tempfile::tempdir().unwrap())
}

fn slowly(release: &Release) {
    let slow = Response::ok(BYTES).slowly(Duration::from_millis(550));
    release.server.set(&release.asset(), slow);
}

fn quietly(_: Option<u8>) -> ControlFlow<()> {
    ControlFlow::Continue(())
}

#[test]
fn a_download_never_takes_the_name_of_an_installer_that_a_setup_awaits() {
    // From GitHub, and then from the mirror, which takes a slow download over.
    for slow in [false, true] {
        // The installer can be gone, and Windows still starts it at the next sign-in.
        for there in [true, false] {
            let release = Release::new(WIN, LATER);
            if slow {
                slowly(&release);
            }
            let (updater, candidate, root) = offer(&release);
            let (running, dir) = (tag(NATIVE), root.path());
            let request = stable(&running);
            // The release was replaced under the same file name.
            let awaited = dir.join(&release.artifact);
            if there {
                fs::write(&awaited, "the setup that was cut off").unwrap();
            }
            fixture::set_computer(Computer {
                awaited: vec![Some(vec![awaited.clone()])],
                free_space: 0,
            });
            let kept = || {
                let old = fs::read(&awaited).ok();
                assert_eq!(old, there.then(|| b"the setup that was cut off".to_vec()));
            };
            for _ in 0..2 {
                // The second time the copy is there.
                let stage = updater.stage(&request, &candidate, dir, &Signer(""), quietly);
                let stage = stage.unwrap();
                assert_eq!(stage.artifact_path(), dir.join(release.staged()));
                assert_eq!(fs::read(stage.artifact_path()).unwrap(), BYTES);
                kept();
            }
            assert_eq!(release.ranges(&release.asset()).len(), 1);
            let mirrored = release.mirrored(&release.artifact);
            assert_eq!(!release.ranges(&mirrored).is_empty(), slow);
            let again = updater.recheck(&request, dir, &Signer("")).unwrap();
            assert_eq!(fs::read(again.artifact_path()).unwrap(), BYTES);
            drop(again);
            Updater::discard(dir).unwrap();
            kept();
            // The lock and the awaited installer.
            assert_eq!(names(dir).len(), 1 + usize::from(there));
        }
    }
}

#[test]
fn an_awaited_installer_with_the_same_bytes_is_the_update() {
    let release = Release::new(WIN, LATER);
    let (updater, candidate, root) = offer(&release);
    let awaited = root.path().join(release.staged());
    fs::write(&awaited, BYTES).unwrap();
    fixture::set_computer(Computer {
        awaited: vec![Some(vec![awaited.clone()])],
        free_space: 0,
    });
    let running = tag(NATIVE);
    let request = stable(&running);
    let stage = updater.stage(&request, &candidate, root.path(), &Signer(""), quietly);
    assert_eq!(stage.unwrap().artifact_path(), awaited);
    assert!(release.ranges(&release.asset()).is_empty());
}

/// What the disk needs beside an installer as long as nobody can say which ones may go.
const SPARE: u64 = 2 * 1024 * 1024 * 1024;

#[test]
fn installers_that_nobody_can_judge_do_not_fill_the_disk() {
    let release = Release::new(WIN, LATER);
    let (updater, candidate, root) = offer(&release);
    let old = root.path().join("EVB-Viewer-0.1.0-x64-setup.exe");
    fs::write(&old, "old").unwrap();
    let running = tag(NATIVE);
    let request = stable(&running);
    let stage = |awaited, free_space| {
        fixture::set_computer(Computer {
            awaited,
            free_space,
        });
        let stage = updater.stage(&request, &candidate, root.path(), &Signer(""), quietly);
        stage.map(drop)
    };
    let enough = SPARE + BYTES.len() as u64;
    // The cleaning keeps every installer. Whoever asks again hears that none is awaited.
    for awaited in [vec![None], vec![None, Some(Vec::new())]] {
        let refused = stage(awaited, enough - 1);
        assert!(matches!(refused, Err(Refusal::Storage(_))), "{refused:?}");
        assert!(old.exists() && release.ranges(&release.asset()).is_empty());
    }
    assert_eq!(stage(vec![None], enough), Ok(()));
    assert!(old.exists());
    // Once somebody can say it, the old one goes and nothing has to be left free.
    Updater::discard(root.path()).unwrap();
    assert_eq!(stage(vec![Some(Vec::new())], 0), Ok(()));
    assert!(!old.exists());
}

#[test]
fn a_slow_download_gets_a_second_copy_beside_it_only_if_the_disk_has_room_for_both() {
    for (free, both) in [(1, false), (2, true)] {
        let release = Release::new(WIN, LATER);
        slowly(&release);
        let (updater, candidate, root) = offer(&release);
        fixture::set_computer(Computer {
            awaited: vec![None],
            free_space: SPARE + free * BYTES.len() as u64,
        });
        let running = tag(NATIVE);
        let request = stable(&running);
        let stage = updater.stage(&request, &candidate, root.path(), &Signer(""), quietly);
        assert_eq!(fs::read(stage.unwrap().artifact_path()).unwrap(), BYTES);
        let mirrored = release.mirrored(&release.artifact);
        assert_eq!(!release.ranges(&mirrored).is_empty(), both);
    }
    // The mirror still takes the place of a source that is gone.
    let release = Release::new(WIN, LATER);
    release.server.set(&release.asset(), Response::status(503));
    let (updater, candidate, root) = offer(&release);
    fixture::set_computer(Computer {
        awaited: vec![None],
        free_space: SPARE + BYTES.len() as u64,
    });
    let running = tag(NATIVE);
    let request = stable(&running);
    let stage = updater.stage(&request, &candidate, root.path(), &Signer(""), quietly);
    assert_eq!(fs::read(stage.unwrap().artifact_path()).unwrap(), BYTES);
}
