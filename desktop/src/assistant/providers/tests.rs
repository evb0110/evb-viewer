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
    let base = vec![
        ("PATH".into(), "/bin".into()),
        ("CLAUDECODE".into(), "1".into()),
        ("EVB_MCP_TOKEN".into(), "stale".into()),
    ];
    let none = |_: &str| None;
    assert_eq!(
        prepare(&codex, &store, &base, &none).err(),
        Some(Blocked::Reauthorize("OPENAI_API_KEY".into()))
    );
    store
        .set("codex", "env:OPENAI_API_KEY", "sk-synthetic-1")
        .unwrap();
    let launch = prepare(&codex, &store, &base, &none).unwrap();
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
        prepare(&instances[1], &store, &base, &none).err(),
        Some(Blocked::Disabled)
    );
    assert_eq!(
        prepare(&instances[4], &store, &base, &none).err(),
        Some(Blocked::SecretArguments)
    );
    *memory.mode.lock().unwrap() = crate::assistant::secrets::double::Mode::Locked;
    assert!(matches!(
        prepare(&codex, &store, &base, &none),
        Err(Blocked::Storage(_))
    ));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), LEGACY);
    let _ = Arc::strong_count(&memory);
}

#[test]
fn a_missing_cli_is_reported_and_nothing_is_searched_beyond_the_named_places() {
    let dir = tempfile::tempdir().unwrap();
    let mut claude = Instance::slot(Driver::Claude, "claude");
    let path = dir.path().as_os_str().to_owned();
    let lookup = move |name: &str| (name == "PATH").then(|| path.clone());
    assert_eq!(resolve(&claude, &lookup), None);
    claude.binary_path = Some(dir.path().join("missing"));
    assert_eq!(resolve(&claude, &lookup), None);
    assert_eq!(
        split_args(r#"--max-turns 4 --name "two words" ''"#),
        ["--max-turns", "4", "--name", "two words", ""]
    );
}
