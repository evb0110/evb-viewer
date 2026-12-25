//! D15. Provider secrets of the native app live behind the OS credential
//! service. The profile keeps only `assistant/native-secrets.json`: a
//! versioned list of references keyed by profile, provider instance and
//! field, each naming the credential's account and its generation. It holds
//! no secret. `providers.json` and its Electron `safeStorage` blobs are
//! never written; a blob is opaque here, so a field that has one and no
//! native entry asks for reauthorization (section 10.1).
//!
//! Rotation writes a new generation before it retires the old one, so a
//! failed write keeps the old credential and a success never leaves two.
//! Deletion and sign-out leave a tombstone: the field stays revoked, and no
//! fallback, including the legacy blob, can make it live again until the
//! user stores a new value.
mod limited;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use crate::store::fsio;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fmt, io,
    path::{Path, PathBuf},
};

const VERSION: u32 = 1;
const FILE: &str = "native-secrets.json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// No credential service, or a locked keyring that would need a prompt.
    Unavailable(String),
    /// The service refused this application.
    Denied,
    /// The user dismissed a system prompt.
    Cancelled,
    Failed(String),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(why) => write!(f, "secure storage is unavailable: {why}"),
            Self::Denied => write!(f, "secure storage denied access"),
            Self::Cancelled => write!(f, "secure storage access was cancelled"),
            Self::Failed(why) => write!(f, "secure storage failed: {why}"),
        }
    }
}

/// One generic-password store: Secret Service, Keychain or Credential Manager.
pub trait Credentials: Send + Sync {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, Failure>;
    fn set(&self, service: &str, account: &str, label: &str, secret: &str) -> Result<(), Failure>;
    fn delete(&self, service: &str, account: &str) -> Result<(), Failure>;
}

/// The platform's credential service, which answers within `limited::LIMIT`. Checks on the Mac use a
/// double: a real Keychain write may raise a system prompt.
pub fn system() -> Box<dyn Credentials> {
    #[cfg(target_os = "linux")]
    return Box::new(limited::Limited::system(linux::SecretService));
    #[cfg(target_os = "macos")]
    return Box::new(limited::Limited::system(macos::Keychain));
    #[cfg(windows)]
    return Box::new(limited::Limited::system(windows::CredentialManager));
    #[allow(unreachable_code)]
    Box::new(Absent)
}

pub struct Absent;

impl Credentials for Absent {
    fn get(&self, _: &str, _: &str) -> Result<Option<String>, Failure> {
        Err(Failure::Unavailable(
            "no credential service on this system".into(),
        ))
    }
    fn set(&self, _: &str, _: &str, _: &str, _: &str) -> Result<(), Failure> {
        Err(Failure::Unavailable(
            "no credential service on this system".into(),
        ))
    }
    fn delete(&self, _: &str, _: &str) -> Result<(), Failure> {
        Err(Failure::Unavailable(
            "no credential service on this system".into(),
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum State {
    Active,
    Revoked,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    instance: String,
    field: String,
    generation: u64,
    state: State,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    version: u32,
    profile: String,
    entries: Vec<Entry>,
    /// Instances whose reader was told to enter the values again.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    told: BTreeSet<String>,
}

/// What the provider can do with one field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Secret {
    Value(String),
    NotConfigured,
    /// An Electron blob, or a native reference whose credential is gone.
    NeedsReauthorization,
    /// The user deleted it or signed out; only a new value revives the field.
    Revoked,
    /// Storage refused or is missing: keep the provider disabled and offer repair.
    Unavailable(Failure),
}

pub struct Store {
    path: PathBuf,
    profile: String,
    service: String,
    credentials: Box<dyn Credentials>,
}

/// Whether `profile` refers to a key that the user has not deleted. The key itself is in the
/// credential service, under that profile's name.
pub(crate) fn holds_keys(profile: &Path) -> bool {
    match std::fs::read(profile.join("assistant").join(FILE)) {
        Ok(bytes) => serde_json::from_slice::<File>(&bytes).map_or(true, |file| {
            file.entries
                .iter()
                .any(|entry| entry.state == State::Active)
        }),
        Err(error) => !fsio::is_missing(&error),
    }
}

fn profile_id(profile: &Path) -> String {
    let digest = Sha256::digest(profile.to_string_lossy().as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

impl Store {
    pub fn open(profile: &Path, credentials: Box<dyn Credentials>) -> Self {
        Self {
            path: profile.join("assistant").join(FILE),
            profile: profile_id(profile),
            service: format!("{} assistant", crate::version::product_name()),
            credentials,
        }
    }

    fn load(&self) -> io::Result<File> {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                let file: File = serde_json::from_slice(&bytes)
                    .map_err(|e| fsio::invalid(format!("native secret references: {e}")))?;
                if file.version != VERSION {
                    return Err(fsio::invalid(format!(
                        "native secret references version {} is not supported",
                        file.version
                    )));
                }
                if file.profile != self.profile {
                    // A copied profile must not reach the original's credentials.
                    return Ok(File {
                        version: VERSION,
                        profile: self.profile.clone(),
                        entries: Vec::new(),
                        told: BTreeSet::new(),
                    });
                }
                Ok(file)
            }
            Err(error) if fsio::is_missing(&error) => Ok(File {
                version: VERSION,
                profile: self.profile.clone(),
                entries: Vec::new(),
                told: BTreeSet::new(),
            }),
            Err(error) => Err(error),
        }
    }

    fn save(&self, file: &File) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fsio::ensure_dir(dir)?;
        }
        let bytes = serde_json::to_vec_pretty(file).map_err(io::Error::other)?;
        fsio::write_atomic(&self.path, &bytes)
    }

    fn account(&self, instance: &str, field: &str, generation: u64) -> String {
        format!("{}/{instance}/{field}#{generation}", self.profile)
    }

    /// The usable value of a field. `legacy_blob`: providers.json has an
    /// encrypted value for it, which this build cannot and must not read.
    pub fn get(&self, instance: &str, field: &str, legacy_blob: bool) -> Secret {
        let file = match self.load() {
            Ok(file) => file,
            Err(error) => return Secret::Unavailable(Failure::Failed(error.to_string())),
        };
        let entry = file
            .entries
            .iter()
            .find(|e| e.instance == instance && e.field == field);
        match entry {
            Some(Entry {
                state: State::Revoked,
                ..
            }) => Secret::Revoked,
            Some(entry) => match self.credentials.get(
                &self.service,
                &self.account(instance, field, entry.generation),
            ) {
                Ok(Some(value)) => Secret::Value(value),
                Ok(None) => Secret::NeedsReauthorization,
                Err(failure) => Secret::Unavailable(failure),
            },
            None if legacy_blob => Secret::NeedsReauthorization,
            None => Secret::NotConfigured,
        }
    }

    /// Whether one of these fields has neither a value nor a tombstone here, and the reader of
    /// `instance` was not told so. Reads the references only.
    pub fn awaits_values(&self, instance: &str, fields: &[String]) -> io::Result<bool> {
        let file = self.load()?;
        let known = |field: &String| {
            let mut entries = file.entries.iter();
            entries.any(|e| e.instance == instance && e.field == *field)
        };
        Ok(!file.told.contains(instance) && !fields.iter().all(known))
    }

    pub fn told(&self, instances: Vec<String>) -> io::Result<()> {
        let mut file = self.load()?;
        file.told.extend(instances);
        self.save(&file)
    }

    /// Stores a new value: explicit consent to (re)authorize the field.
    pub fn set(&self, instance: &str, field: &str, value: &str) -> Result<(), Failure> {
        let mut file = self.load().map_err(|e| Failure::Failed(e.to_string()))?;
        let index = file
            .entries
            .iter()
            .position(|e| e.instance == instance && e.field == field);
        let previous = index.map(|i| file.entries[i].clone());
        let generation = previous.as_ref().map_or(1, |e| e.generation + 1);
        let account = self.account(instance, field, generation);
        let label = format!("{} · {instance} · {field}", crate::version::product_name());
        self.credentials
            .set(&self.service, &account, &label, value)?;
        let entry = Entry {
            instance: instance.into(),
            field: field.into(),
            generation,
            state: State::Active,
        };
        match index {
            Some(i) => file.entries[i] = entry,
            None => file.entries.push(entry),
        }
        if let Err(error) = self.save(&file) {
            // The reference still names the old generation: drop the new one.
            let _ = self.credentials.delete(&self.service, &account);
            return Err(Failure::Failed(error.to_string()));
        }
        // Also a revoked one: the service may have refused to delete it then.
        if let Some(previous) = previous.filter(|p| p.generation > 0) {
            let _ = self.credentials.delete(
                &self.service,
                &self.account(instance, field, previous.generation),
            );
        }
        Ok(())
    }

    /// Deletion or sign-out. The tombstone is written before the credential
    /// goes, so a crash in between can only leave an unreachable credential.
    pub fn revoke(&self, instance: &str, field: &str) -> Result<(), Failure> {
        let mut file = self.load().map_err(|e| Failure::Failed(e.to_string()))?;
        let index = file
            .entries
            .iter()
            .position(|e| e.instance == instance && e.field == field);
        let generation = match index {
            Some(i) => {
                let generation = file.entries[i].generation;
                file.entries[i].state = State::Revoked;
                Some(generation)
            }
            None => {
                file.entries.push(Entry {
                    instance: instance.into(),
                    field: field.into(),
                    generation: 0,
                    state: State::Revoked,
                });
                None
            }
        };
        self.save(&file)
            .map_err(|e| Failure::Failed(e.to_string()))?;
        if let Some(generation) = generation.filter(|g| *g > 0) {
            self.credentials
                .delete(&self.service, &self.account(instance, field, generation))?;
        }
        Ok(())
    }

    /// Forgets every field of a deleted or reset instance. A credential the
    /// service does not delete keeps its tombstone, so none is reachable.
    pub fn forget(&self, instance: &str) -> Result<(), Failure> {
        let mut file = self.load().map_err(|e| Failure::Failed(e.to_string()))?;
        if !file.entries.iter().any(|e| e.instance == instance) {
            return Ok(());
        }
        for entry in file.entries.iter_mut().filter(|e| e.instance == instance) {
            entry.state = State::Revoked;
        }
        self.save(&file)
            .map_err(|e| Failure::Failed(e.to_string()))?;
        let mut refused = None;
        file.entries.retain(|entry| {
            if entry.instance != instance || entry.generation == 0 {
                return entry.instance != instance;
            }
            let account = self.account(instance, &entry.field, entry.generation);
            match self.credentials.delete(&self.service, &account) {
                Ok(()) => false,
                Err(failure) => {
                    refused = Some(failure);
                    true
                }
            }
        });
        self.save(&file)
            .map_err(|e| Failure::Failed(e.to_string()))?;
        refused.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
pub mod double {
    //! An in-memory credential service with the failures section 10.1 names.
    use super::*;
    use std::{collections::BTreeMap, sync::Mutex};

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Mode {
        Normal,
        Locked,
        Absent,
        Denied,
        FailWrites,
        Cancel,
    }

    pub struct Memory {
        pub items: Mutex<BTreeMap<(String, String), String>>,
        pub mode: Mutex<Mode>,
    }

    impl Memory {
        pub fn new() -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                items: Mutex::new(BTreeMap::new()),
                mode: Mutex::new(Mode::Normal),
            })
        }

        fn check(&self, write: bool) -> Result<(), Failure> {
            match *self.mode.lock().unwrap() {
                Mode::Normal => Ok(()),
                Mode::Locked => Err(Failure::Unavailable("the keyring is locked".into())),
                Mode::Absent => Err(Failure::Unavailable("no credential service".into())),
                Mode::Denied => Err(Failure::Denied),
                Mode::FailWrites if write => Err(Failure::Failed("write failed".into())),
                Mode::Cancel if write => Err(Failure::Cancelled),
                _ => Ok(()),
            }
        }
    }

    impl Credentials for std::sync::Arc<Memory> {
        fn get(&self, service: &str, account: &str) -> Result<Option<String>, Failure> {
            self.check(false)?;
            Ok(self
                .items
                .lock()
                .unwrap()
                .get(&(service.into(), account.into()))
                .cloned())
        }
        fn set(&self, service: &str, account: &str, _: &str, secret: &str) -> Result<(), Failure> {
            self.check(true)?;
            self.items
                .lock()
                .unwrap()
                .insert((service.into(), account.into()), secret.into());
            Ok(())
        }
        fn delete(&self, service: &str, account: &str) -> Result<(), Failure> {
            self.check(true)?;
            self.items
                .lock()
                .unwrap()
                .remove(&(service.into(), account.into()));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;
