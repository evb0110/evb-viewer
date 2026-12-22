use super::*;
use crate::assistant::secrets::{Store, double::Memory};
use std::sync::Arc;

const LEGACY: &str = r#"{
  "version": 1,
  "instances": [
    {"id": "codex", "driver": "codex", "displayName": "Codex work", "enabled": true,
     "homePath": "/home/example/.codex-work",
     "environment": [{"name": "OPENAI_BASE_URL", "secret": false, "value": "https://proxy"},
                     {"name": "OPENAI_API_KEY", "secret": true, "encrypted": "djEwAAAAopaque=="}]},
    {"id": "codex-personal", "driver": "codex", "displayName": "Codex personal", "enabled": false},
    {"id": "claude", "driver": "codex", "displayName": "Mislabelled", "enabled": true},
    {"id": "pi-local", "driver": "pi", "displayName": "Pi", "enabled": true,
     "launchArgsSecret": true, "launchArgsEncrypted": "djEwAAAAargs=="}
  ]
}
"#;

fn profile() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = store_path(dir.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, LEGACY).unwrap();
    (dir, path)
}

#[test]
fn instances_derive_in_t3_order_without_touching_the_file() {
    let (dir, path) = profile();
    let Load::Ok(instances) = load(dir.path()) else {
        panic!("unsupported")
    };
    let ids: Vec<&str> = instances.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "codex",
            "codex-personal",
            "codex-mislabelled",
            "claude",
            "pi-local"
        ]
    );
    assert_eq!(instances[0].display_name, "Codex work");
    assert!(instances[0].environment[1].legacy_blob);
    assert_eq!(instances[0].environment[1].value, None);
    assert!(instances[4].launch_args_secret);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), LEGACY);
    let empty = tempfile::tempdir().unwrap();
    let Load::Ok(defaults) = load(empty.path()) else {
        panic!()
    };
    assert_eq!(
        defaults.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        ["codex", "claude"]
    );
    assert!(!store_path(empty.path()).exists());
    std::fs::write(&path, r#"{"version": 2, "instances": []}"#).unwrap();
    assert!(matches!(load(dir.path()), Load::Unsupported(_)));
}

#[test]
fn a_legacy_secret_asks_for_reauthorization_and_a_native_one_launches() {
    let (dir, path) = profile();
    let Load::Ok(instances) = load(dir.path()) else {
        panic!()
    };
    let memory = Memory::new();
    let store = Store::open(dir.path(), Box::new(memory.clone()));
    let mut codex = instances[0].clone();
    codex.binary_path = Some(std::env::current_exe().unwrap());
    let base = ShellEnvironment::new(vec![
        ("TERM".into(), "xterm".into()),
        ("PATH".into(), "/bin".into()),
        ("CLAUDECODE".into(), "1".into()),
        ("EVB_MCP_TOKEN".into(), "stale".into()),
    ]);
    assert_eq!(
        prepare(&codex, &store, &base).err(),
        Some(Blocked::Reauthorize("OPENAI_API_KEY".into()))
    );
    store
        .set("codex", "env:OPENAI_API_KEY", "sk-synthetic-1")
        .unwrap();
    let launch = prepare(&codex, &store, &base).unwrap();
    let env: std::collections::HashMap<_, _> = launch.env.into_iter().collect();
    assert_eq!(
        env.get(std::ffi::OsStr::new("OPENAI_API_KEY")).unwrap(),
        "sk-synthetic-1"
    );
    assert_eq!(
        env.get(std::ffi::OsStr::new("OPENAI_BASE_URL")).unwrap(),
        "https://proxy"
    );
    assert_eq!(
        env.get(std::ffi::OsStr::new("CODEX_HOME")).unwrap(),
        "/home/example/.codex-work"
    );
    assert!(!env.contains_key(std::ffi::OsStr::new("CLAUDECODE")));
    assert!(!env.contains_key(std::ffi::OsStr::new("EVB_MCP_TOKEN")));
    assert_eq!(
        prepare(&instances[1], &store, &base).err(),
        Some(Blocked::Disabled)
    );
    assert_eq!(
        prepare(&instances[4], &store, &base).err(),
        Some(Blocked::SecretArguments)
    );
    *memory.mode.lock().unwrap() = crate::assistant::secrets::double::Mode::Locked;
    assert!(matches!(
        prepare(&codex, &store, &base),
        Err(Blocked::Storage(_))
    ));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), LEGACY);
    let _ = Arc::strong_count(&memory);
}

fn claude_config(home: &Path, folder: Option<&str>, variable: Option<&str>) -> Option<PathBuf> {
    let store = Store::open(home, Box::new(Memory::new()));
    let shell = ShellEnvironment::new(vec![
        ("TERM".into(), "xterm".into()),
        ("HOME".into(), home.into()),
    ]);
    let mut claude = Instance::slot(Driver::Claude, "claude");
    claude.binary_path = Some(std::env::current_exe().unwrap());
    claude.home_path = folder.map(PathBuf::from);
    if let Some(config) = variable {
        claude.environment.push(EnvEntry {
            name: "CLAUDE_CONFIG_DIR".into(),
            value: Some(config.into()),
            secret: false,
            legacy_blob: false,
        });
    }
    let launch = prepare(&claude, &store, &shell).unwrap();
    value(&launch.env, "CLAUDE_CONFIG_DIR").map(PathBuf::from)
}

#[test]
fn claude_expands_the_account_folder_before_the_instance_variable() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        claude_config(dir.path(), Some("~/work-claude"), Some("~/other")),
        Some(dir.path().join("work-claude"))
    );
}

#[test]
fn claude_expands_the_instance_variable_without_an_account_folder() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        claude_config(dir.path(), None, Some("~/other")),
        Some(dir.path().join("other"))
    );
}

#[test]
fn claude_preserves_the_native_keychain_identity_for_the_default_folder() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(claude_config(dir.path(), Some("~/.claude"), None), None);
    assert_eq!(
        claude_config(dir.path(), Some("~/.claude"), Some("~/other")),
        Some(dir.path().join(".claude"))
    );
}

#[test]
fn pi_uses_the_account_folder_before_the_environment() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), Box::new(Memory::new()));
    let shell = ShellEnvironment::new(vec![
        ("TERM".into(), "xterm".into()),
        ("HOME".into(), dir.path().into()),
        ("PI_CODING_AGENT_DIR".into(), "~/default".into()),
    ]);
    let mut pi = Instance::slot(Driver::Pi, "pi-work");
    pi.binary_path = Some(std::env::current_exe().unwrap());
    pi.home_path = Some(r"  ~\work account  ".into());
    let folder = |instance: &Instance| {
        let launch = prepare(instance, &store, &shell).unwrap();
        PathBuf::from(value(&launch.env, "PI_CODING_AGENT_DIR").unwrap())
    };
    assert_eq!(folder(&pi), dir.path().join("work account"));
    pi.home_path = None;
    assert_eq!(folder(&pi), dir.path().join("default"));
    pi.environment.push(EnvEntry {
        name: "PI_CODING_AGENT_DIR".into(),
        value: Some("relative-folder".into()),
        secret: false,
        legacy_blob: false,
    });
    assert_eq!(
        folder(&pi),
        std::env::current_dir().unwrap().join("relative-folder")
    );
}

#[test]
fn codex_shadow_shares_configuration_but_keeps_its_own_login() {
    use std::fs;
    let (dir, path) = profile();
    let store = Store::open(dir.path(), Box::new(Memory::new()));
    let shell = ShellEnvironment::new(vec![
        ("TERM".into(), "xterm".into()),
        ("HOME".into(), dir.path().into()),
        ("CODEX_HOME".into(), dir.path().join("inherited").into()),
    ]);
    let base = dir.path().join("base");
    let shadow = dir.path().join("work");
    fs::create_dir(&base).unwrap();
    fs::create_dir(base.join("sessions")).unwrap();
    let private = [
        "auth.json",
        "auth.lock",
        "models_cache.json",
        "log",
        "memories",
        "tmp",
        ".DS_Store",
    ];
    for entry in private.into_iter().chain(["config.toml"]) {
        fs::write(base.join(entry), entry).unwrap();
    }
    let file = serde_json::json!({"version": 1, "instances": [{
        "id": "codex", "driver": "codex", "enabled": true, "displayName": "Work",
        "homePath": "~/base", "shadowHomePath": "~/work",
        "binaryPath": std::env::current_exe().unwrap(),
    }]})
    .to_string();
    fs::write(&path, &file).unwrap();
    let Load::Ok(mut accounts) = load(dir.path()) else {
        panic!()
    };
    let mut codex = accounts.remove(0);
    let launch = prepare(&codex, &store, &shell).unwrap();
    assert_eq!(value(&launch.env, "CODEX_HOME"), Some(shadow.as_os_str()));
    assert!(shadow.is_dir());
    for entry in private {
        assert!(!shadow.join(entry).is_symlink() && !shadow.join(entry).exists());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&shadow).unwrap().permissions().mode() & 0o077,
            0
        );
        for entry in ["config.toml", "sessions"] {
            assert_eq!(fs::read_link(shadow.join(entry)).unwrap(), base.join(entry));
        }
    }
    fs::write(shadow.join("auth.json"), "work login").unwrap();
    fs::write(base.join("added-later"), "").unwrap();
    prepare(&codex, &store, &shell).unwrap();
    assert_eq!(
        fs::read_to_string(shadow.join("auth.json")).unwrap(),
        "work login"
    );
    assert_eq!(
        fs::read_to_string(base.join("auth.json")).unwrap(),
        "auth.json"
    );
    assert!(!shadow.join("added-later").exists());
    codex.home_path = Some(shadow);
    assert_eq!(
        prepare(&codex, &store, &shell).err(),
        Some(Blocked::Home("dialogs.agentAssistant.shadowSameAsBase"))
    );
    codex.home_path = None;
    codex.shadow_home_path = Some(base.join("auth.json"));
    assert!(matches!(
        prepare(&codex, &store, &shell),
        Err(Blocked::Home(_))
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), file);
}

#[test]
fn a_missing_cli_is_reported_and_nothing_is_searched_beyond_the_named_places() {
    let dir = tempfile::tempdir().unwrap();
    let mut claude = Instance::slot(Driver::Claude, "claude");
    let path = dir.path().as_os_str().to_owned();
    let lookup = vec![("PATH".into(), path)];
    assert_eq!(resolve(&claude, &lookup), None);
    claude.binary_path = Some(dir.path().join("missing"));
    assert_eq!(resolve(&claude, &lookup), None);
    assert_eq!(
        split_args(r#"--max-turns 4 --name "two words" ''"#),
        ["--max-turns", "4", "--name", "two words", ""]
    );
}

#[cfg(unix)]
#[test]
fn all_provider_launches_and_registration_share_the_cached_login_environment() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let shell = ShellEnvironment::new(double::npm(home));
    let store = Store::open(home, Box::new(Memory::new()));
    let bin = home.join("login bin");
    double::script(
        &bin.join("node"),
        r#"#!/bin/sh
[ "$2" = --version ] && [ "$INSTANCE" = configured ] && [ -z "$CLAUDECODE$EVB_MCP_TOKEN" ] || exit 1
printf 'stub 1.0'
"#,
    );
    for driver in Driver::ALL {
        let mut instance = Instance::slot(driver, driver.id());
        let cli = if driver == Driver::Codex {
            home.join("codex")
        } else {
            bin.join(driver.id())
        };
        double::script(&cli, "#!/usr/bin/env node\n");
        instance.environment.push(EnvEntry {
            name: "INSTANCE".into(),
            value: Some("configured".into()),
            secret: false,
            legacy_blob: false,
        });
        let launch = prepare(&instance, &store, &shell).unwrap();
        assert_eq!(launch.program, cli);
        let status = std::process::Command::new(&launch.program)
            .env_clear()
            .envs(launch.env)
            .arg("--version")
            .output()
            .unwrap();
        assert!(status.status.success());
        assert_eq!(status.stdout, b"stub 1.0");
    }
    let codex = codex_cli(&shell).unwrap();
    assert_eq!(codex.program, home.join("codex"));
    assert_eq!(value(&codex.env, "EVB_MCP_TOKEN"), None);
    assert_eq!(value(&codex.env, "CLAUDECODE"), None);
    assert_eq!(std::fs::read(home.join("invocations")).unwrap(), b"x");
}

#[cfg(unix)]
#[test]
fn node_beside_the_configured_cli_is_available_even_without_a_profile() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let store = Store::open(home, Box::new(Memory::new()));
    let mut instance = Instance::slot(Driver::Pi, "pi");
    instance.binary_path = Some(home.join("pi"));
    double::script(&home.join("pi"), "#!/usr/bin/env node\n");
    double::script(&home.join("node"), "#!/bin/sh\nprintf 'sibling'");
    let shell = ShellEnvironment::new(vec![
        ("SHELL".into(), home.join("absent").into()),
        ("PATH".into(), "/usr/bin:/bin".into()),
    ]);
    let launch = prepare(&instance, &store, &shell).unwrap();
    let result = std::process::Command::new(launch.program)
        .env_clear()
        .envs(launch.env)
        .output()
        .unwrap();
    assert_eq!(result.stdout, b"sibling");
}
