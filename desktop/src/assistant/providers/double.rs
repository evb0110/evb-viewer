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
        accent_color: None,
        enabled: true,
        binary_path: Some(fake_provider()),
        home_path: None,
        shadow_home_path: None,
        launch_args: None,
        launch_args_secret: false,
        launch_args_blob: false,
        environment: Vec::new(),
        custom_models: Vec::new(),
        hidden_models: Vec::new(),
        customized: true,
    }
}

pub fn script(path: &std::path::Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// A provider installed by npm. Only the login shell knows where Node lives.
pub fn npm(home: &std::path::Path) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let bin = home.join("login bin");
    std::fs::create_dir(&bin).unwrap();
    script(&home.join("codex"), "#!/usr/bin/env node\n");
    script(
        &bin.join("node"),
        "#!/bin/sh\nshift\nexec \"$DOUBLE\" \"$@\"\n",
    );
    let shell = home.join("zsh");
    script(
        &shell,
        r#"#!/bin/sh
[ "$1" = -ilc ] || exit 1
case "$2" in "(trap - DEBUG) 2>/dev/null && trap - DEBUG; "*) ;; *) exit 1 ;; esac
if read -r ignored; then exit 1; fi
printf 'profile banner\n'
printf x >> "$HOME/invocations"
export PATH="$HOME/login bin:$PATH"
export CLAUDECODE=stale EVB_MCP_TOKEN=stale
exec /bin/sh -c "$2"
"#,
    );
    vec![
        ("HOME".into(), home.into()),
        ("SHELL".into(), shell.into()),
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("CODEX_CLI_PATH".into(), home.join("codex").into()),
        ("DOUBLE".into(), fake_provider().into()),
    ]
}
