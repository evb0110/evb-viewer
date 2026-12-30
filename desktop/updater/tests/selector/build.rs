//! Build-time fence for the test-only fixture transport. Cargo exposes
//! PROFILE here even when a release profile enables debug assertions.

fn main() {
    println!("cargo::rerun-if-changed=tests/selector/build.rs");
    if cfg!(feature = "fixture") {
        assert!(
            std::env::var("PROFILE").as_deref() == Ok("debug")
                && std::env::var("OPT_LEVEL").as_deref() == Ok("0"),
            "fixture trust is restricted to unoptimized debug tests"
        );
    }
}
