//! End-to-end selection against private HTTPS with separate Landing, REST,
//! download and mirror routes. The staged bytes are inert synthetic fixtures.
#![cfg(feature = "fixture")]

#[path = "selector/server.rs"]
mod server;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use evb_updater::{
    Arch, Candidate, Channel, CheckRequest, Disposition, Distribution, Os, PublisherEvidence,
    PublisherPolicy, PublisherVerifier, Refusal, ReleaseTag, Selection, Target, Updater,
    fixture::FixtureConfig,
};
use serde_json::{Value, json};
use server::{Response, Server};
use sha2::{Digest, Sha256, Sha512};
use std::{fs, path::Path};

const LATEST: &str = "/landing/api/releases/latest";
const NIGHTLY: &str = "/landing/api/releases/latest?channel=nightly";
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
const UNSIGNED: PublisherPolicy = PublisherPolicy::WindowsUnenrolled;
const SIGNED: PublisherPolicy = PublisherPolicy::WindowsAuthenticode {
    publisher: "Example",
};
const APPLE: PublisherPolicy = PublisherPolicy::MacDeveloperId {
    team_id: "TEST000001",
    bundle_id: "com.evb.viewer",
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

fn tag(text: &str) -> ReleaseTag {
    ReleaseTag::parse_tag(text).unwrap()
}

fn check(running: &ReleaseTag) -> CheckRequest<'_> {
    CheckRequest {
        running,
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
    }
}

fn landing(server: &Server, path: &str, selected: &str) {
    server.set(
        path,
        Response::ok(json!({"release":{"tag":selected}}).to_string())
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
        let server = Server::new();
        let version = &version_tag[1..];
        let (metadata, suffix) = match target {
            WIN => ("latest-win-x64.yml", "x64-setup.exe"),
            ARM => ("latest-win-arm64.yml", "arm64-setup.exe"),
            MAC => ("latest-mac.yml", "arm64.zip"),
            _ => unreachable!(),
        };
        let artifact = format!("EVB-Viewer-{version}-{suffix}");
        let digest = STANDARD.encode(Sha512::digest(BYTES));
        let feed = format!(
            "version: {version}\nfiles:\n  - url: {artifact}\n    sha512: {digest}\n    size: {}\npath: {artifact}\nsha512: {digest}\nreleaseDate: '2026-12-20T00:00:00.000Z'\n",
            BYTES.len()
        );
        let nightly = tag(version_tag).channel() == Channel::Nightly;
        landing(&server, LATEST, if nightly { STABLE } else { version_tag });
        landing(&server, NIGHTLY, if nightly { version_tag } else { TAG });
        let assets = [(metadata, feed.as_bytes()), (&artifact, BYTES)].map(|(name, bytes)| {
            let download = format!("{DOWNLOAD}/{version_tag}/{name}");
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
        let record =
            json!({"tag_name":version_tag,"draft":false,"prerelease":nightly,"assets":assets});
        let release = Self {
            server,
            tag: version_tag.into(),
            record,
            feed,
            metadata: metadata.into(),
            artifact,
        };
        release.publish();
        release
    }

    fn publish(&self) {
        self.server.set(
            &format!("{REST}/{}", self.tag),
            Response::ok(self.record.to_string()),
        );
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
        Updater::fixture(config(&self.server, target, policy)).unwrap()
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
fn nightly_opt_in_checks_the_target_feed_even_when_stable_is_newer() {
    let mut release = Release::new(WIN, TAG);
    landing(&release.server, LATEST, "v9.0.0");
    let updater = release.updater(WIN, UNSIGNED);
    let probe = updater.probe_nightly(None).unwrap().unwrap();
    assert!(
        release
            .updater(ARM, UNSIGNED)
            .probe_nightly(None)
            .unwrap()
            .is_none()
    );
    assert!(
        !release
            .server
            .requests()
            .iter()
            .any(|(url, _)| url == LATEST || url.ends_with(&release.artifact))
    );
    let running = tag("v9.0.0");
    assert!(matches!(updater.check_after_opt_in(&running, probe),
        Ok(Selection::UpToDate { latest: Some(newest), .. }) if newest == running));
    let probe = updater.probe_nightly(None).unwrap().unwrap();
    let before = release.server.requests().len();
    release.server.set(NIGHTLY, Response::status(503));
    release.server.set(LATEST, Response::status(503));
    let Selection::Available(offer) = updater.check_after_opt_in(&tag(STABLE), probe).unwrap()
    else {
        panic!("expected the already authenticated offer");
    };
    assert_eq!(offer.tag, tag(TAG));
    assert_eq!(offer.cohort.as_deref(), Some(COHORT));
    let requests = release.server.requests();
    assert_eq!(requests.len(), before + 1);
    assert_eq!(requests.last().unwrap().0, LATEST);
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        updater.stage(&check(&tag(STABLE)), &offer, dir.path(), &Signer("")),
        Err(Refusal::Withdrawn { .. })
    ));
    landing(&release.server, NIGHTLY, TAG);
    release.replace_feed(release.feed.replace("x64-setup", "arm64-setup"));
    assert!(matches!(
        updater.probe_nightly(None),
        Err(Refusal::Metadata(_))
    ));
    release.server.set(NIGHTLY, Response::status(503));
    assert!(updater.probe_nightly(None).unwrap().is_none());
}

#[test]
fn authenticated_download_and_locked_handoff_for_each_direct_target() {
    for (target, policy, signer) in [
        (WIN, UNSIGNED, ""),
        (ARM, SIGNED, "Example"),
        (MAC, APPLE, "TEST000001"),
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
            .stage(&request, &candidate, dir, &Signer(signer))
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
            updater.stage(&request, &candidate, dir, &Signer(signer)),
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
                .filter(|(path, _)| path == &format!("{REST}/{TAG}"))
                .count(),
            3
        );
        for (index, (path, headers)) in requests.iter().enumerate() {
            let cookie = headers
                .to_lowercase()
                .contains(&format!("cookie: evb_release_cohort={COHORT}"));
            assert_eq!(cookie, index > 0 && path.starts_with(LATEST), "{path}");
        }
        fs::write(dir.join("handoff.json"), "keep").unwrap();
        Updater::discard(dir).unwrap();
        assert!(!dir.join("stage.json").exists());
        assert!(!dir.join(&release.artifact).exists());
        assert_eq!(fs::read(dir.join("handoff.json")).unwrap(), b"keep");
    }
}

#[test]
fn landing_channels_pauses_and_forward_only_selection() {
    let release = Release::new(WIN, "v0.1.631");
    let updater = release.updater(WIN, UNSIGNED);
    let running = tag(TAG);
    let request = check(&running);
    assert_eq!(available(&updater, &request).tag, tag("v0.1.631"));
    let stable = CheckRequest {
        channel: Channel::Stable,
        ..request
    };
    landing(&release.server, LATEST, STABLE);
    assert!(
        matches!(updater.check(&stable), Ok(Selection::UpToDate { latest: Some(t), .. }) if t == tag(STABLE))
    );
    assert!(
        matches!(updater.check(&request), Ok(Selection::UpToDate { latest: Some(t), .. }) if t == running)
    );
    release.server.set(LATEST, Response::status(503));
    release.server.set(NIGHTLY, Response::status(503));
    assert!(matches!(
        updater.check(&request),
        Ok(Selection::UpToDate { latest: None, .. })
    ));
    landing(&release.server, LATEST, TAG);
    assert!(updater.check(&stable).is_err());
    landing(&release.server, LATEST, "v0.1.631");
    release.server.set(NIGHTLY, Response::status(500));
    assert!(matches!(
        updater.check(&request),
        Err(Refusal::Unavailable(_))
    ));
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
        updater.stage(&request, &candidate, dir, &Signer("")),
        Err(Refusal::Integrity(_))
    ));
    release.replace_feed(original);
    release.record["assets"][1]["digest"] = json!(format!("sha256:{}", "0".repeat(64)));
    release.publish();
    let candidate = available(&updater, &request);
    assert!(matches!(
        updater.stage(&request, &candidate, dir, &Signer("")),
        Err(Refusal::Integrity(_))
    ));
    assert!(!dir.join("stage.json").exists());
    assert!(!dir.join(format!("{}.partial", release.artifact)).exists());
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
        Updater::for_this_build(Distribution::Store),
        Err(Refusal::UnsupportedTarget(_))
    ));
    assert!(matches!(
        Updater::fixture(config(&release.server, MAC, UNSIGNED)),
        Err(Refusal::UnsupportedTrustPath(_))
    ));
    for os in [Os::Linux, Os::MacOs] {
        assert!(matches!(
            Updater::fixture(config(
                &release.server,
                Target {
                    os,
                    arch: Arch::X64
                },
                UNSIGNED
            )),
            Err(Refusal::UnsupportedTarget(_))
        ));
    }
}

#[test]
fn redirects_are_scoped_and_mirror_must_match_authenticated_assets() {
    for selected in [TAG, "v0.1.631"] {
        let release = Release::new(WIN, selected);
        let updater = release.updater(WIN, UNSIGNED);
        let running = tag(STABLE);
        let request = check(&running);
        let server = &release.server;
        let channel = if selected == TAG { "nightly/" } else { "" };
        let key = format!("{channel}releases/{selected}/{}", release.metadata);
        let mirror = format!("/mirror/{key}");
        server.redirect(&release.download(&release.metadata), 302, "/forbidden");
        server.set(
            &release.download(&release.artifact),
            Response::ok(vec![0; BYTES.len()]),
        );
        let candidate = available(&updater, &request);
        let root = tempfile::tempdir().unwrap();
        drop(
            updater
                .stage(&request, &candidate, root.path(), &Signer(""))
                .unwrap(),
        );
        assert!(server.requests().iter().any(|(path, _)| path
            == &format!(
                "/objects/{channel}releases/{selected}/{}?signature=1",
                release.artifact
            )));

        for (code, path) in [
            (307, "/objects/forbidden?signature=1".into()),
            (302, format!("/objects/{key}?signature=1")),
        ] {
            server.redirect(&mirror, code, &path);
            assert!(updater.check(&request).is_err());
        }
        server.set(&mirror, Response::ok(release.feed.as_bytes()));
        assert!(updater.check(&request).is_err());
        server.redirect(&release.download(&release.metadata), 302, "/assets/extra");
        server.redirect("/assets/extra", 302, "/forbidden");
        assert!(updater.check(&request).is_err());
        server.redirect(&format!("{REST}/{selected}"), 302, "/assets/forbidden");
        assert!(updater.check(&request).is_err());
        server.redirect(LATEST, 302, "/assets/forbidden");
        assert!(updater.check(&request).is_err());
        assert!(
            !server
                .requests()
                .iter()
                .any(|(path, _)| path.contains("forbidden"))
        );
    }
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
    let stage = || updater.stage(&request, &candidate, dir, &Signer("Example"));
    let handoff = || updater.recheck(&request, dir, &Signer("Example"));
    let receipt = dir.join("stage.json");
    let artifact = dir.join(&release.artifact);
    let gone = || assert!(!receipt.exists() && !artifact.exists());
    let server = &release.server;

    server.set(NIGHTLY, Response::status(503));
    assert!(matches!(stage(), Err(Refusal::Withdrawn { .. })));
    gone();
    landing(server, NIGHTLY, TAG);
    assert!(matches!(
        updater.stage(&request, &candidate, dir, &Signer("Other")),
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
        server.set(&format!("{REST}/{TAG}"), Response::status(status));
        let refusal = handoff().err().unwrap();
        assert_eq!(refusal.disposition(), Disposition::Retry);
        assert!(receipt.exists() && artifact.exists());
    }
    release.publish();
    drop(handoff().unwrap());
    server.set(NIGHTLY, Response::status(503));
    assert!(matches!(handoff(), Err(Refusal::Withdrawn { .. })));
    gone();
    assert!(matches!(
        updater.check(&request),
        Ok(Selection::UpToDate { .. })
    ));
    landing(server, NIGHTLY, TAG);
    drop(stage().unwrap());
    landing(server, NIGHTLY, "v0.1.631-nightly.20261220.3");
    assert!(matches!(handoff(), Err(Refusal::Superseded { .. })));
    gone();
    landing(server, NIGHTLY, TAG);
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
    let partial = dir.join(format!("{}.partial", release.artifact));
    fs::write(&partial, "interrupted").unwrap();
    fs::write(dir.join("stage.json.partial"), "interrupted").unwrap();
    let download = release.download(&release.artifact);
    release.server.set(
        &format!("/mirror/nightly/releases/{TAG}/{}", release.artifact),
        Response::status(503),
    );
    // Close the TLS stream after a prefix, despite a correct Content-Length.
    let mut truncated = Response::ok(BYTES);
    truncated.body.truncate(3);
    release.server.set(&download, truncated);
    assert!(
        updater
            .stage(&request, &candidate, dir, &Signer(""))
            .is_err()
    );
    assert!(!partial.exists() && !dir.join("stage.json").exists());
    for len in [BYTES.len() - 1, BYTES.len() + 1] {
        release.server.set(&download, Response::ok(vec![0; len]));
        assert!(matches!(
            updater.stage(&request, &candidate, dir, &Signer("")),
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
            .stage(&request, &candidate, dir, &Signer(""))
            .unwrap(),
    );
    release.server.set(&download, Response::status(500));
    drop(
        updater
            .stage(&request, &candidate, dir, &Signer(""))
            .unwrap(),
    );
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
