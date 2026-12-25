use super::{
    double::{Memory, Mode},
    *,
};

/// A keyring whose writes wait until the user has answered.
struct Waiting {
    memory: std::sync::Arc<Memory>,
    answer: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    written: std::sync::Mutex<Vec<String>>,
}

impl Credentials for Waiting {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, Failure> {
        self.memory.get(service, account)
    }
    fn set(&self, service: &str, account: &str, label: &str, secret: &str) -> Result<(), Failure> {
        // Ends when the sender is dropped.
        let _ = self.answer.lock().unwrap().recv();
        self.written.lock().unwrap().push(secret.to_owned());
        self.memory.set(service, account, label, secret)
    }
    fn delete(&self, service: &str, account: &str) -> Result<(), Failure> {
        self.memory.delete(service, account)
    }
}

#[test]
fn a_keyring_that_does_not_answer_is_given_up_and_cannot_undo_a_later_write() {
    use limited::{LIMIT, Limited, Line};
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };
    let (user, answer) = std::sync::mpsc::channel();
    let keyring = Arc::new(Waiting {
        memory: Memory::new(),
        answer: Mutex::new(answer),
        written: Mutex::default(),
    });
    let line = Arc::new(Line::start());
    let hasty = Limited::new(line.clone(), Duration::from_millis(50), keyring.clone());
    let unanswered = Err(Failure::Unavailable("the keyring does not answer".into()));
    for value in ["first", "second"] {
        assert_eq!(hasty.set("service", "account", "", value), unanswered);
    }
    drop(user);
    let patient = Limited::new(line, LIMIT, keyring.clone());
    patient.set("service", "account", "", "last").unwrap();
    assert_eq!(
        patient.get("service", "account"),
        Ok(Some("last".to_owned()))
    );
    // Of the two that were given up, only the one that had started can still be written.
    let written = keyring.written.lock().unwrap();
    assert!(written.len() <= 2, "{written:?}");
    assert_eq!(written.last().unwrap(), "last");
}

/// The app can end between the record of a removal and the deletion in the service.
#[test]
fn a_retired_value_is_unusable_at_once_and_deleted_by_the_next_run() {
    let profile = tempfile::tempdir().unwrap();
    let memory = Memory::new();
    let store = || Store::open(profile.path(), Box::new(memory.clone()));
    for (instance, field) in [
        ("reset", "env:KEY"),
        ("edited", "env:KEY"),
        ("kept", "env:KEY"),
    ] {
        store().set(instance, field, instance).unwrap();
    }
    let references = Store::open(profile.path(), Box::new(Absent));
    references.retire("reset").unwrap();
    references
        .retire_fields("edited", &["env:KEY".to_owned()])
        .unwrap();
    // Quit. The next run has the values left in the service, and none of them is used.
    assert_eq!(memory.items.lock().unwrap().len(), 3);
    let values =
        || ["reset", "edited", "kept"].map(|instance| store().get(instance, "env:KEY", false));
    let expected = [
        Secret::Revoked,
        Secret::Revoked,
        Secret::Value("kept".into()),
    ];
    assert_eq!(values(), expected);
    // A service that refuses is asked again.
    *memory.mode.lock().unwrap() = double::Mode::Locked;
    store().delete_retired();
    *memory.mode.lock().unwrap() = double::Mode::Normal;
    assert_eq!(memory.items.lock().unwrap().len(), 3);
    store().delete_retired();
    assert_eq!(memory.items.lock().unwrap().len(), 1);
    assert_eq!(values(), expected);
}

/// The provider is reset on the UI thread while the service still stores its value.
#[test]
fn a_value_retired_while_it_is_stored_does_not_come_back() {
    struct Late(std::sync::Arc<Memory>, PathBuf);
    impl Credentials for Late {
        fn get(&self, service: &str, account: &str) -> Result<Option<String>, Failure> {
            self.0.get(service, account)
        }
        fn set(&self, service: &str, account: &str, _: &str, new: &str) -> Result<(), Failure> {
            self.0.set(service, account, "", new)?;
            Store::open(&self.1, Box::new(Absent)).retire("codex")
        }
        fn delete(&self, service: &str, account: &str) -> Result<(), Failure> {
            self.0.delete(service, account)
        }
    }
    let profile = tempfile::tempdir().unwrap();
    let memory = Memory::new();
    let late = Late(memory.clone(), profile.path().to_owned());
    let late = Store::open(profile.path(), Box::new(late));
    // The first value of a field, and then one that replaces another.
    assert!(late.set("codex", "env:KEY", "first").is_err());
    assert!(memory.items.lock().unwrap().is_empty());
    let store = Store::open(profile.path(), Box::new(memory.clone()));
    store.set("codex", "env:KEY", "old").unwrap();
    assert!(late.set("codex", "env:KEY", "new").is_err());
    assert_eq!(late.get("codex", "env:KEY", false), Secret::Revoked);
    store.forget("codex").unwrap();
    assert!(memory.items.lock().unwrap().is_empty());
}

const PROVIDERS: &[u8] = br#"{"version":1,"instances":[{"id":"claude","driver":"claude","displayName":"Claude","enabled":true,"environment":[{"name":"ANTHROPIC_API_KEY","secret":true,"encrypted":"djEwAAAAopaque=="}]}]}"#;

fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files(&path));
        } else {
            out.push((path.clone(), std::fs::read(&path).unwrap()));
        }
    }
    out
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

#[test]
fn native_secrets_round_trip_while_providers_json_stays_byte_identical() {
    let profile = tempfile::tempdir().unwrap();
    let providers = profile.path().join("assistant").join("providers.json");
    std::fs::create_dir_all(providers.parent().unwrap()).unwrap();
    std::fs::write(&providers, PROVIDERS).unwrap();
    let memory = Memory::new();
    let store = Store::open(profile.path(), Box::new(memory.clone()));
    let field = "env:ANTHROPIC_API_KEY";
    // The Electron blob is opaque: reauthorize, never decrypt or copy it.
    assert_eq!(
        store.get("claude", field, true),
        Secret::NeedsReauthorization
    );
    assert_eq!(
        store.get("claude", "env:OTHER", false),
        Secret::NotConfigured
    );
    store.set("claude", field, "synthetic-first").unwrap();
    assert_eq!(
        store.get("claude", field, true),
        Secret::Value("synthetic-first".into())
    );
    store.set("claude", field, "synthetic-second").unwrap();
    assert_eq!(
        store.get("claude", field, true),
        Secret::Value("synthetic-second".into())
    );
    // Rotation leaves exactly one credential, the new one.
    assert_eq!(memory.items.lock().unwrap().len(), 1);
    assert_eq!(std::fs::read(&providers).unwrap(), PROVIDERS);
    // No value reaches any file in the profile.
    for (path, bytes) in files(profile.path()) {
        for value in ["synthetic-first", "synthetic-second"] {
            assert!(
                !contains(&bytes, value),
                "{} holds a secret",
                path.display()
            );
        }
    }
    let references = std::fs::read_to_string(profile.path().join("assistant").join(FILE)).unwrap();
    assert!(references.contains("\"version\": 1") && references.contains("\"generation\": 2"));
}

#[test]
fn an_account_whose_old_secrets_cannot_be_read_is_told_once() {
    use crate::assistant::providers::store::UnreadSecrets;
    let accounts = |ids: &[(&str, bool)]| {
        let instances: Vec<_> = ids
            .iter()
            .map(|(id, enabled)| {
                serde_json::json!({"id": id, "driver": "claude", "displayName": format!("Name {id}"),
                    "enabled": enabled,
                    "environment": [{"name": "KEY", "secret": true, "encrypted": "b3BhcXVl"},
                        {"name": "PLAIN", "secret": false, "value": "x"}]})
            })
            .collect();
        serde_json::json!({"version": 1, "instances": instances}).to_string()
    };
    let profile = tempfile::tempdir().unwrap();
    assert!(UnreadSecrets::find(profile.path()).is_none());
    let providers = profile.path().join("assistant").join("providers.json");
    std::fs::create_dir_all(providers.parent().unwrap()).unwrap();
    let written = accounts(&[
        ("claude", true),
        ("claude_new", true),
        ("claude_gone", true),
        ("claude_off", false),
    ]);
    std::fs::write(&providers, &written).unwrap();
    let store = Store::open(profile.path(), Box::new(Memory::new()));
    // A value entered here, or deleted here, needs no notice.
    store.set("claude_new", "env:KEY", "synthetic").unwrap();
    store.revoke("claude_gone", "env:KEY").unwrap();
    let strings = crate::shell::catalog::Strings::new(0);
    let notice = UnreadSecrets::find(profile.path())
        .unwrap()
        .notice(&strings);
    assert!(notice.contains("\u{2068}Name claude\u{2069}"), "{notice}");
    // It comes again until it was shown.
    UnreadSecrets::find(profile.path()).unwrap().told();
    assert!(UnreadSecrets::find(profile.path()).is_none());
    // Later changes keep that, and an account added since is told on its own.
    store.set("claude", "env:OTHER", "synthetic").unwrap();
    assert!(UnreadSecrets::find(profile.path()).is_none());
    assert_eq!(std::fs::read_to_string(&providers).unwrap(), written);
    std::fs::write(
        &providers,
        accounts(&[("claude", true), ("claude_2", true)]),
    )
    .unwrap();
    let notice = UnreadSecrets::find(profile.path())
        .unwrap()
        .notice(&strings);
    assert!(notice.contains("\u{2068}Name claude_2\u{2069}"), "{notice}");
}

#[test]
fn deletion_and_sign_out_cannot_be_undone_by_a_fallback() {
    let profile = tempfile::tempdir().unwrap();
    let memory = Memory::new();
    let store = Store::open(profile.path(), Box::new(memory.clone()));
    let field = "env:OPENAI_API_KEY";
    store.set("codex", field, "synthetic").unwrap();
    store.revoke("codex", field).unwrap();
    assert!(memory.items.lock().unwrap().is_empty());
    // Even with an Electron blob present, the field stays revoked.
    assert_eq!(store.get("codex", field, true), Secret::Revoked);
    // A revocation before any native value also blocks the legacy blob.
    store.revoke("codex", "env:LEGACY_ONLY").unwrap();
    assert_eq!(store.get("codex", "env:LEGACY_ONLY", true), Secret::Revoked);
    // Only fresh consent, a new value, revives it.
    store.set("codex", field, "synthetic-new").unwrap();
    assert_eq!(
        store.get("codex", field, true),
        Secret::Value("synthetic-new".into())
    );
    // A credential removed behind our back asks for reauthorization.
    memory.items.lock().unwrap().clear();
    assert_eq!(
        store.get("codex", field, false),
        Secret::NeedsReauthorization
    );
}

#[test]
fn locked_absent_denied_failed_and_cancelled_storage_keep_the_previous_state() {
    let profile = tempfile::tempdir().unwrap();
    let memory = Memory::new();
    let store = Store::open(profile.path(), Box::new(memory.clone()));
    let field = "env:KEY";
    store.set("pi", field, "kept").unwrap();
    for (mode, expected) in [
        (Mode::FailWrites, Failure::Failed("write failed".into())),
        (Mode::Cancel, Failure::Cancelled),
        (Mode::Denied, Failure::Denied),
        (
            Mode::Locked,
            Failure::Unavailable("the keyring is locked".into()),
        ),
        (
            Mode::Absent,
            Failure::Unavailable("no credential service".into()),
        ),
    ] {
        *memory.mode.lock().unwrap() = mode;
        assert_eq!(store.set("pi", field, "replacement"), Err(expected));
        *memory.mode.lock().unwrap() = Mode::Normal;
        assert_eq!(
            store.get("pi", field, false),
            Secret::Value("kept".into()),
            "after {:?}",
            store.get("pi", field, false)
        );
    }
    *memory.mode.lock().unwrap() = Mode::Locked;
    assert!(matches!(
        store.get("pi", field, false),
        Secret::Unavailable(Failure::Unavailable(_))
    ));
    assert!(matches!(
        Store::open(profile.path(), Box::new(Absent)).get("pi", field, false),
        Secret::Unavailable(_)
    ));
}

#[test]
fn a_copied_profile_cannot_reach_the_original_credentials() {
    let original = tempfile::tempdir().unwrap();
    let memory = Memory::new();
    Store::open(original.path(), Box::new(memory.clone()))
        .set("codex", "env:K", "synthetic")
        .unwrap();
    let copy = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(copy.path().join("assistant")).unwrap();
    std::fs::copy(
        original.path().join("assistant").join(FILE),
        copy.path().join("assistant").join(FILE),
    )
    .unwrap();
    let copied = Store::open(copy.path(), Box::new(memory.clone()));
    assert_eq!(copied.get("codex", "env:K", false), Secret::NotConfigured);
}

/// The real OS service. Run on BGK (Secret Service) or Windows with
/// `EVB_SECRET_SERVICE_CHECK=1`; never on the Mac, where a Keychain write may prompt.
#[cfg(not(target_os = "macos"))]
#[test]
#[ignore = "touches the OS credential service"]
fn system_credential_service_round_trip() {
    assert_eq!(
        std::env::var("EVB_SECRET_SERVICE_CHECK").as_deref(),
        Ok("1")
    );
    let profile = tempfile::tempdir().unwrap();
    let providers = profile.path().join("assistant").join("providers.json");
    std::fs::create_dir_all(providers.parent().unwrap()).unwrap();
    std::fs::write(&providers, PROVIDERS).unwrap();
    let store = Store::open(profile.path(), system());
    let field = "env:EVB_SYNTHETIC_CHECK";
    let value = format!("synthetic-{}", crate::store::fsio::random_hex(8));
    store.set("check", field, &value).unwrap();
    assert_eq!(
        store.get("check", field, false),
        Secret::Value(value.clone())
    );
    let rotated = format!("{value}-rotated");
    store.set("check", field, &rotated).unwrap();
    assert_eq!(
        store.get("check", field, false),
        Secret::Value(rotated.clone())
    );
    // The first generation is gone from the service itself.
    let first = store.account("check", field, 1);
    assert_eq!(store.credentials.get(&store.service, &first), Ok(None));
    store.revoke("check", field).unwrap();
    assert_eq!(store.get("check", field, false), Secret::Revoked);
    let second = store.account("check", field, 2);
    assert_eq!(store.credentials.get(&store.service, &second), Ok(None));
    assert_eq!(std::fs::read(&providers).unwrap(), PROVIDERS);
    for (path, bytes) in files(profile.path()) {
        assert!(
            !contains(&bytes, &value),
            "{} holds a secret",
            path.display()
        );
    }
    println!("system credential service round trip: ok");
}
