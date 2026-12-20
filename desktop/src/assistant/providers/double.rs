//! The provider test double: `examples/fake-provider.rs`, which `cargo test`
//! builds beside the test executable. A run filtered to the binary
//! (`--bin evb-viewer-next`) doesn't rebuild examples: `cargo build --examples` first.
use super::{Driver, Instance};
use std::path::PathBuf;

pub fn fake_provider() -> PathBuf {
    let exe = std::env::current_exe().expect("test executable");
    let name = format!("fake-provider{}", std::env::consts::EXE_SUFFIX);
    // The profile directory holds `examples/`, wherever Cargo put the test.
    exe.ancestors()
        .map(|dir| dir.join("examples").join(&name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!(
                "build the double first: cargo build --example fake-provider (from {})",
                exe.display()
            )
        })
}

pub fn instance(id: &str, driver: Driver) -> Instance {
    Instance {
        id: id.into(),
        driver,
        display_name: format!("{} ({id})", driver.label()),
        enabled: true,
        binary_path: Some(fake_provider()),
        home_path: None,
        launch_args: None,
        launch_args_secret: false,
        launch_args_blob: false,
        environment: Vec::new(),
        custom_models: Vec::new(),
        hidden_models: Vec::new(),
    }
}
