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
            "codex_mislabelled",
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
        prepare(&codex, &store, &base, dir.path()).err(),
        Some(Blocked::Reauthorize("OPENAI_API_KEY".into()))
    );
    store
        .set("codex", "env:OPENAI_API_KEY", "sk-synthetic-1")
        .unwrap();
    let launch = prepare(&codex, &store, &base, dir.path()).unwrap();
    let env: std::collections::HashMap<_, _> = launch.env.into_iter().collect();
    assert_eq!(
        env.get(std::ffi::OsStr::new("OPENAI_API_KEY")).unwrap(),
        "sk-synthetic-1"
    );
    assert_eq!(
        env.get(std::ffi::OsStr::new("OPENAI_BASE_URL")).unwrap(),
        "https://proxy"
    );
    // Windows adds the working folder's drive to a path that starts at the root.
    let home = Path::new("/home/example/.codex-work");
    assert_eq!(
        env.get(std::ffi::OsStr::new("CODEX_HOME")).unwrap(),
        std::path::absolute(dir.path().join(home))
            .unwrap()
            .as_os_str()
    );
    assert!(!env.contains_key(std::ffi::OsStr::new("CLAUDECODE")));
    assert!(!env.contains_key(std::ffi::OsStr::new("EVB_MCP_TOKEN")));
    assert_eq!(
        prepare(&instances[1], &store, &base, dir.path()).err(),
        Some(Blocked::Disabled)
    );
    assert_eq!(
        prepare(&instances[4], &store, &base, dir.path()).err(),
        Some(Blocked::SecretArguments)
    );
    *memory.mode.lock().unwrap() = crate::assistant::secrets::double::Mode::Locked;
    assert!(matches!(
        prepare(&codex, &store, &base, dir.path()),
        Err(Blocked::Storage(_))
    ));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), LEGACY);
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
    let launch = prepare(&claude, &store, &shell, home).unwrap();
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
    let provider_cwd = dir.path().join("assistant").join("cwd");
    let folder = |instance: &Instance| {
        let launch = prepare(instance, &store, &shell, &provider_cwd).unwrap();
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
    assert_eq!(folder(&pi), provider_cwd.join("relative-folder"));
}

#[test]
fn imported_codex_accounts_launch_with_their_own_shadow_homes() {
    let (stable, path) = profile();
    let next = tempfile::tempdir().unwrap();
    let binary = std::env::current_exe().unwrap();
    let accounts = [
        ("codex", "Codex", "personal"),
        ("codex-work", "Work", "work"),
    ];
    let instances = accounts.map(|(id, name, home)| {
        serde_json::json!({
            "id": id, "driver": "codex", "displayName": name, "enabled": true,
            "binaryPath": binary, "homePath": "~/base", "shadowHomePath": format!("~/{home}"),
        })
    });
    std::fs::write(
        path,
        serde_json::json!({"version": 1, "instances": instances}).to_string(),
    )
    .unwrap();

    crate::stable_import::run_sync(stable.path(), next.path());
    let Load::Ok(instances) = load(next.path()) else {
        panic!("imported providers must load");
    };
    let store = Store::open(next.path(), Box::new(Memory::new()));
    let shell = ShellEnvironment::new(vec![
        ("HOME".into(), next.path().into()),
        ("TERM".into(), "xterm".into()),
    ]);
    for (id, _, home) in accounts {
        let instance = instances.iter().find(|instance| instance.id == id).unwrap();
        let launch = prepare(instance, &store, &shell, next.path()).unwrap();
        assert_eq!(
            value(&launch.env, "CODEX_HOME"),
            Some(next.path().join(home).as_os_str()),
            "{id}",
        );
    }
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
    let launch = prepare(&codex, &store, &shell, dir.path()).unwrap();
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
    prepare(&codex, &store, &shell, dir.path()).unwrap();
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
        prepare(&codex, &store, &shell, dir.path()).err(),
        Some(Blocked::Refused("dialogs.agentAssistant.shadowSameAsBase"))
    );
    codex.home_path = None;
    codex.shadow_home_path = Some(base.join("auth.json"));
    assert!(matches!(
        prepare(&codex, &store, &shell, dir.path()),
        Err(Blocked::Refused(_))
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
        Some(
            ["--max-turns", "4", "--name", "two words", ""]
                .map(String::from)
                .into()
        )
    );
    assert_eq!(
        split_args(r#""a \"b\" \\" 'c\d'"#),
        Some([r#"a "b" \"#, r"c\d"].map(String::from).into())
    );
    assert_eq!(split_args("--name \"open"), None);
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
        let launch = prepare(&instance, &store, &shell, home).unwrap();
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
    let launch = prepare(&instance, &store, &shell, home).unwrap();
    let result = std::process::Command::new(launch.program)
        .env_clear()
        .envs(launch.env)
        .output()
        .unwrap();
    assert_eq!(result.stdout, b"sibling");
}

const OWN: &str = r#"{
  "version": 1,
  "future": [1, 2],
  "instances": [
    {"id": "codex", "driver": "codex", "displayName": "Codex", "enabled": true, "future": {"a": 1},
     "environment": [{"name": "KEY", "secret": true, "note": "mine"}, {"name": "URL", "secret": false, "value": "x"}],
     "customModels": [{"slug": "one", "future": true}]},
    {"id": "gemini", "driver": "gemini", "displayName": "Later", "enabled": true},
    {"id": "pi_work", "driver": "pi", "displayName": "Work", "enabled": true}
  ]
}"#;

struct Files {
    dir: tempfile::TempDir,
    memory: Arc<Memory>,
    secrets: Store,
}

impl Files {
    fn new(text: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = store_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        let memory = Memory::new();
        let secrets = Store::open(dir.path(), Box::new(memory.clone()));
        Self {
            dir,
            memory,
            secrets,
        }
    }

    fn text(&self) -> String {
        std::fs::read_to_string(store_path(self.dir.path())).unwrap()
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.text()).unwrap()
    }

    fn edit(
        &self,
        id: &str,
        values: &[(&str, &str)],
        change: impl Fn(&mut Instance),
    ) -> Result<(Instance, Instance), store::Refused> {
        let values = values
            .iter()
            .map(|(f, v)| (f.to_string(), v.to_string()))
            .collect();
        store::whole::edit(self.dir.path(), &self.secrets, id, &values, change)
    }

    fn stored(&self) -> Vec<String> {
        self.memory
            .items
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect()
    }
}

#[test]
fn the_writer_changes_one_record_and_keeps_what_it_does_not_know() {
    let files = Files::new(OWN);
    let (before, after) = files
        .edit("codex", &[], |i| {
            i.display_name = "  Work  ".into();
            i.accent_color = Some("#7C3AED".into());
            i.binary_path = Some(" /bin/codex ".into());
            i.custom_models.push((" two ".into(), Some("two".into())));
            i.hidden_models = vec!["a".into(), "a".into(), " ".into()];
        })
        .unwrap();
    assert!(before.accent_color.is_none() && after.display_name == "Work");
    assert!(!before.starts_like(&after));
    let mut expected: serde_json::Value = serde_json::from_str(OWN).unwrap();
    let record = &mut expected["instances"][0];
    record["displayName"] = "Work".into();
    record["accentColor"] = "#7C3AED".into();
    record["binaryPath"] = "/bin/codex".into();
    record["customModels"] = serde_json::json!([{"slug": "one", "future": true}, {"slug": "two"}]);
    record["hiddenModels"] = serde_json::json!(["a"]);
    assert_eq!(files.json(), expected);

    // A name or a colour restarts nothing.
    let (before, after) = files
        .edit("codex", &[], |i| {
            i.display_name = "Other".into();
            i.accent_color = None;
        })
        .unwrap();
    assert!(before.starts_like(&after));
    assert!(files.json()["instances"][0]["accentColor"].is_null());
}

#[test]
fn legacy_paths_and_models_load_as_the_writer_stores_them() {
    let files = Files::new(
        r#"{"version":1,"instances":[{"id":"codex","driver":"codex","enabled":true,"displayName":"Codex","binaryPath":" cli ","customModels":[{"slug":" model "},{"slug":"model"}],"hiddenModels":[" old ","old"]}]}"#,
    );
    let Load::Ok(instances) = load(files.dir.path()) else {
        panic!()
    };
    assert_eq!(instances[0].binary_path, Some("cli".into()));
    assert_eq!(instances[0].custom_models, [("model".into(), None)]);
    assert_eq!(instances[0].hidden_models, ["old"]);
}

#[test]
fn a_model_id_that_was_saved_is_read_back() {
    let files = Files::new(OWN);
    // 128 UTF-16 units, 256 bytes.
    let slug = "\u{436}".repeat(128);
    let model = (slug.clone(), None);
    files
        .edit("codex", &[], |i| i.custom_models.push(model.clone()))
        .unwrap();
    let Load::Ok(instances) = load(files.dir.path()) else {
        panic!()
    };
    assert!(instances[0].custom_models.contains(&model));
}

#[test]
fn a_file_the_writer_does_not_understand_stays_as_it_is() {
    for text in [
        "{",
        "[]",
        r#"{"version": 2, "instances": []}"#,
        r#"{"version": 1}"#,
    ] {
        let files = Files::new(text);
        let nothing = Vec::new();
        assert!(files.edit("codex", &[], |i| i.enabled = false).is_err());
        let added = Instance::slot(Driver::Pi, "pi");
        assert!(store::whole::add(files.dir.path(), &files.secrets, added, &nothing).is_err());
        assert!(store::whole::remove(files.dir.path(), &files.secrets, "codex").is_err());
        assert_eq!(files.text(), text);
    }
    // One record of a default slot from a newer version is not replaced.
    let text =
        r#"{"version": 1, "instances": [{"id": "codex", "driver": "codex", "enabled": "auto"}]}"#;
    let files = Files::new(text);
    assert!(files.edit("codex", &[], |i| i.enabled = false).is_err());
    assert_eq!(files.text(), text);
}

#[test]
fn secret_values_stay_out_of_the_file_and_go_with_their_provider() {
    let files = Files::new(OWN);
    let key = store::env_field("KEY");
    files.edit("codex", &[(&key, "value-1")], |_| {}).unwrap();
    files
        .edit("codex", &[(store::LAUNCH_ARGS, "--token value-2")], |i| {
            i.launch_args = Some("--old".into());
            i.launch_args_secret = true;
        })
        .unwrap();
    files.secrets.set("pi_work", &key, "value-3").unwrap();
    assert_eq!(files.stored().len(), 3);
    let record = &files.json()["instances"][0];
    assert_eq!(record["launchArgsSecret"], true);
    assert!(record["launchArgs"].is_null());
    assert_eq!(record["environment"][0]["note"], "mine");
    assert!(!files.text().contains("value-"));

    // A variable that is removed takes its value along.
    files
        .edit("codex", &[], |i| i.environment.retain(|e| e.name != "KEY"))
        .unwrap();
    assert_eq!(files.secrets.get("codex", &key, false), Secret::Revoked);
    assert_eq!(files.stored().len(), 2);

    // A refused credential changes nothing.
    let before = files.text();
    *files.memory.mode.lock().unwrap() = crate::assistant::secrets::double::Mode::Locked;
    let refused = files.edit("codex", &[(&key, "value-4")], |i| i.enabled = false);
    assert!(refused.is_err());
    assert_eq!(files.text(), before);
    *files.memory.mode.lock().unwrap() = crate::assistant::secrets::double::Mode::Normal;

    // Reset: the default slot is untouched again, and only its secrets go.
    store::whole::remove(files.dir.path(), &files.secrets, "codex").unwrap();
    assert_eq!(files.stored(), ["value-3"]);
    assert_eq!(
        files.secrets.get("codex", &key, false),
        Secret::NotConfigured
    );
    let Load::Ok(instances) = load(files.dir.path()) else {
        panic!()
    };
    assert_eq!(instances[0], Instance::slot(Driver::Codex, "codex"));
    // Delete.
    store::whole::remove(files.dir.path(), &files.secrets, "pi_work").unwrap();
    assert!(files.stored().is_empty());
    let left = files.json()["instances"].clone();
    assert_eq!(left.as_array().unwrap().len(), 1);
    assert_eq!(left[0]["id"], "gemini");
}

/// The credential service refuses the clean-up after the file was written.
#[test]
fn a_removed_secret_the_service_keeps_is_reported_and_removed_later() {
    use crate::assistant::secrets::double::Mode;
    let files = Files::new(OWN);
    let key = store::env_field("KEY");
    let values = [(key.as_str(), "value-1"), (store::LAUNCH_ARGS, "value-2")];
    files
        .edit("codex", &values, |i| i.launch_args_secret = true)
        .unwrap();
    *files.memory.mode.lock().unwrap() = Mode::FailWrites;
    let refused = files.edit("codex", &[], |i| {
        i.environment.retain(|e| e.name != "KEY");
        i.launch_args_secret = false;
    });
    assert_eq!(refused, Err(store::Refused::SecretNotRemoved));
    assert!(!files.text().contains("KEY") && !files.text().contains("launchArgs"));
    // Neither value can be used, though the service still has both.
    for field in [key.as_str(), store::LAUNCH_ARGS] {
        assert_eq!(files.secrets.get("codex", field, false), Secret::Revoked);
    }
    assert_eq!(files.stored().len(), 2);

    // A new value of the field takes the old one along, and Reset the rest.
    *files.memory.mode.lock().unwrap() = Mode::Normal;
    files.secrets.set("codex", &key, "value-3").unwrap();
    assert_eq!(files.stored().len(), 2);
    *files.memory.mode.lock().unwrap() = Mode::FailWrites;
    let refused = store::whole::remove(files.dir.path(), &files.secrets, "codex");
    assert_eq!(refused, Err(store::Refused::SecretNotRemoved));
    *files.memory.mode.lock().unwrap() = Mode::Normal;
    files.secrets.forget("codex").unwrap();
    assert!(files.stored().is_empty());
}

#[test]
fn the_writer_checks_what_stables_does() {
    let files = Files::new(OWN);
    let refused = |change: fn(&mut Instance)| files.edit("pi_work", &[], change).is_err();
    let variable = |name: &str| EnvEntry {
        name: name.into(),
        secret: false,
        value: None,
        legacy_blob: false,
    };
    assert!(refused(|i| i.shadow_home_path = Some("/x".into())));
    assert!(refused(|i| i.custom_models = vec![("x".repeat(129), None)]));
    for names in [&["1A"][..], &["A-B"], &["A", "A"], &[""]] {
        let environment: Vec<EnvEntry> = names.iter().map(|n| variable(n)).collect();
        let result = files.edit("pi_work", &[], |i| {
            i.environment = environment.clone();
        });
        assert!(result.is_err(), "{names:?}");
    }
    let nothing = Vec::new();
    for id in [
        "",
        "Pi",
        "-x",
        "pi_work",
        "gemini",
        "claude",
        &"x".repeat(65),
    ] {
        let instance = Instance::slot(Driver::Pi, id);
        let added = store::whole::add(files.dir.path(), &files.secrets, instance, &nothing);
        assert!(added.is_err(), "{id}");
    }
    assert_eq!(files.text(), OWN);

    let used = ["codex", "codex_2", "codex_work"].map(String::from);
    let id = |name| store::available_id(Driver::Codex, name, &used);
    assert_eq!(id(""), "codex_3");
    assert_eq!(id("Codex"), "codex_3");
    assert_eq!(id("Work"), "codex_work_2");
    assert_eq!(id(" My  Team! "), "codex_my_team");
    assert_eq!(id("\u{420}\u{430}\u{431}"), "");
    let mut second = Instance::slot(Driver::Codex, "codex_2");
    assert_eq!(second.label(), "Codex 2");
    second.display_name = "Work".into();
    assert_eq!(second.label(), "Work");
}

#[test]
fn cut_01637_replace_recovers_providers_and_refuses_unsettleable_journal() {
    // A cut replacement restores the custom instance and clears the journal.
    let recovered = tempfile::tempdir().unwrap();
    let file = store_path(recovered.path());
    let old = br#"{"version":1,"instances":[{"id":"pi_work","driver":"pi","displayName":"Work Pi","enabled":true}]}"#;
    let staged = br#"{"version":1,"instances":[]}"#;
    let (backup, journal) = crate::store::replace::write_cut_01637_replace(&file, old, staged);
    let Load::Ok(instances) = load(recovered.path()) else {
        panic!("recovered providers.json should load");
    };
    assert!(instances.iter().any(|i| i.id == "pi_work"));
    assert_eq!(std::fs::read(&file).unwrap(), old);
    assert!(!journal.exists());
    assert!(!backup.exists());

    // An unsettled journal must block writes and leave the files untouched.
    let blocked = tempfile::tempdir().unwrap();
    let blocked_file = store_path(blocked.path());
    let (backup, journal) =
        crate::store::replace::write_cut_01637_replace(&blocked_file, old, staged);
    std::fs::remove_file(&backup).unwrap();
    let journal_before = std::fs::read(&journal).unwrap();
    assert!(matches!(load(blocked.path()), Load::Unsupported(_)));
    assert!(store::put_add(blocked.path(), Instance::slot(Driver::Pi, "pi_new")).is_err());
    assert!(!blocked_file.exists());
    assert_eq!(std::fs::read(&journal).unwrap(), journal_before);
}

#[test]
fn tool_done_event_classifies_refused_stopped_partial_and_unknown_across_shapes() {
    use serde_json::json;
    // Codex item/completed with status "completed" but structuredContent.ok == false -> Failed.
    assert_eq!(
        tool_done_event(
            Some("c1"),
            None,
            Some("completed"),
            &json!({"structuredContent": {"ok": false, "error": "already running"}})
        ),
        Event::ToolDone {
            call: Some("c1".into()),
            outcome: ToolOutcome::Failed,
        }
    );
    // Claude tool_result array content with partial Save -> Unconfirmed.
    assert_eq!(
        tool_done_event(
            Some("c2"),
            Some(false),
            None,
            &json!([{"type": "text", "text": "{\"pendingChangesAfterSave\":true}"}])
        ),
        Event::ToolDone {
            call: Some("c2".into()),
            outcome: ToolOutcome::Unconfirmed,
        }
    );
    // Claude tool_result array content with stopped OCR -> Interrupted.
    assert_eq!(
        tool_done_event(
            Some("c3"),
            Some(true),
            None,
            &json!([{"type": "text", "text": "{\"ok\":false,\"ocr\":{\"outcome\":\"cancelled\"}}"}])
        ),
        Event::ToolDone {
            call: Some("c3".into()),
            outcome: ToolOutcome::Interrupted,
        }
    );
    // Unknown status and no is_error flag -> Unconfirmed (never inferred Completed).
    assert_eq!(
        tool_done_event(Some("c4"), None, None, &json!({})),
        Event::ToolDone {
            call: Some("c4".into()),
            outcome: ToolOutcome::Unconfirmed,
        }
    );
}

#[test]
fn only_allowlisted_whole_artifact_writes_produce_settlement_targets() {
    use serde_json::json;
    // Allowlisted whole-artifact writes carry their document/tab target.
    assert_eq!(
        action_target("file.save", &json!({"id": "file.save", "tabId": "t1"})),
        Some("|t1".into())
    );
    assert_ne!(
        action_target("file.save", &json!({"id": "file.save", "tabId": "t1"})),
        action_target("file.save", &json!({"id": "file.save", "tabId": "t2"}))
    );
    assert_eq!(
        action_target(
            "bookmarks.apply_plan",
            &json!({"id": "bookmarks.apply_plan", "windowId": 2, "tabId": "t1", "input": {"items": []}})
        ),
        Some("2|t1".into())
    );

    // Selection-, page-, or history-dependent writes and partial edits NEVER get a settlement target.
    for action in [
        "page_ops.delete_selected",
        "page_ops.rotate_cw_selected",
        "bookmarks.delete",
        "annotation.delete",
        "history.undo",
        "ocr.start",
        "page_labels.apply_plan",
    ] {
        assert_eq!(
            action_target(action, &json!({"id": action, "tabId": "t1"})),
            None,
            "{action} must not produce a settlement target"
        );
    }

    // Non-object args or conflicting outer/inner tabId cannot prove identity -> None.
    assert_eq!(action_target("file.save", &json!(null)), None);
    assert_eq!(
        action_target(
            "file.save",
            &json!({"id": "file.save", "tabId": "t1", "input": {"tabId": "t2"}})
        ),
        None
    );
}

#[test]
fn bare_names_searches_windows_suffixes_without_changing_explicit_extensions() {
    assert_eq!(
        bare_names(Path::new("codex"), true),
        vec![PathBuf::from("codex.exe"), PathBuf::from("codex.cmd")]
    );
    assert_eq!(
        bare_names(Path::new("codex.cmd"), true),
        vec![PathBuf::from("codex.cmd")]
    );
    assert_eq!(
        bare_names(Path::new("codex"), false),
        vec![PathBuf::from("codex")]
    );
}

#[test]
fn codex_and_claude_resolve_relative_home_paths_against_provider_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let provider_cwd = dir.path().join("assistant").join("cwd");
    std::fs::create_dir_all(&provider_cwd).unwrap();
    let bin = std::env::current_exe().unwrap();
    let secrets = Store::open(dir.path(), Box::new(Memory::new()));
    let shell = ShellEnvironment::new(vec![(
        OsString::from("HOME"),
        dir.path().as_os_str().to_owned(),
    )]);

    for (driver, var) in [
        (Driver::Codex, "CODEX_HOME"),
        (Driver::Claude, "CLAUDE_CONFIG_DIR"),
        (Driver::Pi, "PI_CODING_AGENT_DIR"),
    ] {
        let mut instance = Instance::slot(driver, driver.id());
        instance.binary_path = Some(bin.clone());
        instance.home_path = Some(PathBuf::from("relative-assistant-home"));
        let launch = prepare(&instance, &secrets, &shell, &provider_cwd).expect("prepare succeeds");
        let resolved = value(&launch.env, var).expect("home env var set");
        assert_eq!(
            Path::new(resolved),
            provider_cwd.join("relative-assistant-home"),
            "{var} must resolve against provider cwd, not app current_dir"
        );
    }
}

#[cfg(unix)]
#[test]
fn configured_secrets_are_redacted_in_provider_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let provider_cwd = dir.path().join("assistant").join("cwd");
    std::fs::create_dir_all(&provider_cwd).unwrap();
    let script = dir.path().join("emit-secret-err");
    double::script(
        &script,
        "#!/bin/sh\necho \"denied env=corp-custom-secret-9876 arg=launch-arg-secret-5432 home=$CODEX_HOME\" >&2\nexit 1\n",
    );
    let secrets = Store::open(dir.path(), Box::new(Memory::new()));
    secrets
        .set("codex", "env:CUSTOM_TOKEN", "corp-custom-secret-9876")
        .unwrap();
    secrets
        .set(
            "codex",
            store::LAUNCH_ARGS,
            "--token=launch-arg-secret-5432",
        )
        .unwrap();
    secrets
        .set("codex", "env:CODEX_HOME", "secret-account-dir-4321")
        .unwrap();
    let shell = ShellEnvironment::new(vec![(
        OsString::from("HOME"),
        dir.path().as_os_str().to_owned(),
    )]);
    let mut instance = Instance::slot(Driver::Codex, "codex");
    instance.binary_path = Some(script.clone());
    instance.launch_args_secret = true;
    instance.environment = vec![
        EnvEntry {
            name: "CUSTOM_TOKEN".into(),
            value: None,
            secret: true,
            legacy_blob: false,
        },
        EnvEntry {
            name: "CODEX_HOME".into(),
            value: None,
            secret: true,
            legacy_blob: false,
        },
    ];
    let launch = prepare(&instance, &secrets, &shell, &provider_cwd).expect("prepare succeeds");
    assert_eq!(
        account::home(&instance, &launch),
        None,
        "secret-marked CODEX_HOME must not be exposed as Status.home"
    );

    let (lines, received) = std::sync::mpsc::channel();
    let provider = crate::assistant::process::Provider::spawn(
        crate::assistant::process::Spec {
            diagnostics: launch.diagnostics.clone(),
            program: &launch.program,
            args: Vec::new(),
            env: launch.env.clone(),
            cwd: &provider_cwd,
            within: None,
        },
        lines,
    )
    .expect("spawn succeeds");
    let finished = provider
        .finish(
            &received,
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        )
        .expect("script exits quickly");
    assert!(!finished.stderr.contains("corp-custom-secret-9876"));
    assert!(!finished.stderr.contains("launch-arg-secret-5432"));
    assert!(!finished.stderr.contains("secret-account-dir-4321"));
    assert!(
        finished.stderr.contains("[redacted]"),
        "expected [redacted] in diagnostic, got: {}",
        finished.stderr
    );
}

#[cfg(unix)]
#[test]
fn stderr_tail_never_starts_inside_a_configured_secret() {
    use crate::assistant::process::{Provider, Spec};
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("long-diagnostic");
    double::script(
        &script,
        "#!/bin/sh\nprintf '%s%4088s' \"$PRIVATE_VALUE\" x >&2\n",
    );
    let mut instance = Instance::slot(Driver::Codex, "codex");
    instance.binary_path = Some(script);
    instance.environment.push(EnvEntry {
        name: "PRIVATE_VALUE".into(),
        value: None,
        secret: true,
        legacy_blob: false,
    });
    let secrets = Store::open(dir.path(), Box::new(Memory::new()));
    secrets
        .set("codex", "env:PRIVATE_VALUE", "synthetic-tailpart")
        .unwrap();
    let shell = ShellEnvironment::new(vec![("TERM".into(), "xterm".into())]);
    let launch = prepare(&instance, &secrets, &shell, dir.path()).unwrap();
    let (lines, received) = std::sync::mpsc::channel();
    let provider = Provider::spawn(
        Spec {
            diagnostics: launch.diagnostics,
            program: &launch.program,
            args: Vec::new(),
            env: launch.env,
            cwd: dir.path(),
            within: None,
        },
        lines,
    )
    .unwrap();
    let output = provider
        .finish(
            &received,
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        )
        .unwrap();
    assert!(!output.stderr.contains("tailpart"));
    assert!(output.stderr.contains("[redacted]"));
}
