//! Build-time fence for the two non-production transports. Cargo exposes
//! PROFILE here even when a release profile enables debug assertions.
#[cfg(feature = "rehearsal-feed")]
#[path = "../../src/version.rs"]
pub mod version;

fn main() {
    println!("cargo::rerun-if-changed=tests/selector/build.rs");
    if cfg!(feature = "fixture") {
        assert!(
            std::env::var("PROFILE").as_deref() == Ok("debug")
                && std::env::var("OPT_LEVEL").as_deref() == Ok("0")
                && !cfg!(feature = "rehearsal-feed"),
            "fixture trust is restricted to unoptimized debug tests without rehearsal-feed"
        );
    }
    #[cfg(feature = "rehearsal-feed")]
    verify_rehearsal();
}

#[cfg(feature = "rehearsal-feed")]
fn verify_rehearsal() {
    use std::{env, fs, path::PathBuf};
    println!("cargo::rerun-if-changed=src/version.rs");
    for name in [
        "EVB_APP_VERSION",
        "EVB_REHEARSAL_ORIGIN",
        "EVB_REHEARSAL_CA_DER",
    ] {
        println!("cargo::rerun-if-env-changed={name}");
    }
    let version = env::var("EVB_APP_VERSION").expect("rehearsal-feed requires EVB_APP_VERSION");
    assert!(
        version::ReleaseTag::parse_version(&version).is_some_and(|tag| tag.is_rehearsal()),
        "rehearsal-feed requires EVB_APP_VERSION=0.0.1-nightly.YYYYMMDD.N or 0.1.60000 to 0.1.65535"
    );
    let origin =
        env::var("EVB_REHEARSAL_ORIGIN").expect("rehearsal-feed requires EVB_REHEARSAL_ORIGIN");
    let port = origin
        .strip_prefix("https://127.0.0.1:")
        .and_then(|p| p.parse::<u16>().ok());
    assert!(
        port.is_some_and(|p| p != 0 && origin == format!("https://127.0.0.1:{p}")),
        "EVB_REHEARSAL_ORIGIN must be https://127.0.0.1:<port>"
    );
    let path = PathBuf::from(
        env::var_os("EVB_REHEARSAL_CA_DER").expect("rehearsal-feed requires EVB_REHEARSAL_CA_DER"),
    );
    assert!(
        path.is_absolute(),
        "EVB_REHEARSAL_CA_DER must be an absolute path"
    );
    println!("cargo::rerun-if-changed={}", path.display());
    let der = fs::read(path).expect("cannot read EVB_REHEARSAL_CA_DER");
    webpki::anchor_from_trusted_cert(&der.as_slice().into()).expect("invalid EVB_REHEARSAL_CA_DER");
}
