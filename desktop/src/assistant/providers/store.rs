//! The one writer of Next's own `assistant/providers.json`, after
//! `saveAssistantInstanceConfigs`. An edit reads the file again, changes the
//! record of one instance and replaces the file in one step, so fields and
//! instances this build does not know stay as they are. A file it cannot
//! read, or of a newer version, is refused and left alone. A secret value
//! goes to the credential store only; the file says that a field is secret.
use super::{Driver, Instance, StoredInstance, store_path};
use crate::{
    assistant::{
        chat::Notice,
        secrets::{self, Store},
    },
    shell::catalog::Strings,
    store::fsio,
};
use serde_json::{Map, Value, json};
use std::path::Path;

/// The credential field of an instance's secret launch arguments.
pub const LAUNCH_ARGS: &str = "launchArgs";
/// `customModelSchema`: the longest slug or name, in UTF-16 units.
const MODEL_TEXT_LIMIT: usize = 128;

pub(super) fn model_text_fits(text: &str) -> bool {
    text.trim().encode_utf16().count() <= MODEL_TEXT_LIMIT
}

/// The credential field of a secret variable.
pub fn env_field(name: &str) -> String {
    format!("env:{name}")
}

/// Why an edit was not saved, or not completely.
#[derive(Debug, PartialEq)]
pub enum Refused {
    Notice(Notice),
    Io(String),
    /// The file has the change, but the credential store kept a removed secret.
    SecretNotRemoved,
}

impl Refused {
    fn notice(key: &'static str, params: &[(&'static str, &str)]) -> Self {
        Self::Notice(Notice::new(key, params))
    }

    pub fn render(&self, strings: &Strings) -> String {
        match self {
            Self::Notice(notice) => notice.render(strings),
            Self::Io(why) => format!("providers.json: {why}"),
            Self::SecretNotRemoved => strings
                .text("dialogs.agentAssistant.secretNotRemoved")
                .to_owned(),
        }
    }
}

impl From<secrets::Failure> for Refused {
    fn from(failure: secrets::Failure) -> Self {
        match failure {
            secrets::Failure::Unavailable(_) => {
                Self::notice("dialogs.agentAssistant.secureStorageUnavailable", &[])
            }
            failure => Self::Io(failure.to_string()),
        }
    }
}

/// `normalizeAssistantAccentColor`.
pub fn accent(color: &str) -> Option<String> {
    let color = color.trim();
    let hex = color.strip_prefix('#')?;
    (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| color.to_owned())
}

/// `ASSISTANT_INSTANCE_ID_PATTERN`.
pub fn valid_id(id: &str) -> bool {
    let word = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    (1..=64).contains(&id.len())
        && word(id.as_bytes()[0])
        && id.bytes().all(|b| word(b) || matches!(b, b'_' | b'-'))
}

/// `deriveAvailableAssistantInstanceId`: `codex`, `codex_2`, `codex_work`.
/// Empty when the name has no letter or digit an id can hold.
pub fn available_id(driver: Driver, name: &str, used: &[String]) -> String {
    let name = name.trim();
    let base = if name.is_empty() || name == driver.label() {
        driver.id().to_owned()
    } else {
        let mut slug = String::new();
        for c in name.to_lowercase().chars() {
            if c.is_ascii_alphanumeric() {
                slug.push(c);
            } else if !slug.is_empty() && !slug.ends_with('_') {
                slug.push('_');
            }
        }
        let slug: String = slug.trim_end_matches('_').chars().take(48).collect();
        if slug.is_empty() {
            return slug;
        }
        format!("{}_{slug}", driver.id())
    };
    let taken = |id: &str| used.iter().any(|used| used == id);
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}_{n}"))
        .find(|id| !taken(id))
        .expect("a free suffix")
}

/// The file as it is, or an empty one when there is none.
pub(super) fn read(profile: &Path) -> Result<Value, String> {
    let path = store_path(profile);
    let Some(bytes) = crate::store::replace::read_recovered(&path, || std::fs::read(&path))
        .map_err(|error| error.to_string())?
    else {
        return Ok(json!({"version": 1, "instances": []}));
    };
    let file: Value = crate::bounded_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if file["version"].as_f64() != Some(1.0) {
        return Err(format!("providers.json version {}", file["version"]));
    }
    if !file["instances"].is_array() {
        return Err("providers.json has no instances".into());
    }
    Ok(file)
}

pub(super) fn records(file: &Value) -> &[Value] {
    file["instances"].as_array().map_or(&[], Vec::as_slice)
}

pub(super) type Derived = Vec<(Option<usize>, Instance)>;

/// The instances and the record each one comes from. A default slot without a
/// record is synthesized; a record this build does not understand is skipped.
pub(super) fn derive(records: &[Value]) -> Derived {
    derive_with_remaps(records).0
}

/// Like `derive`, also returning `(legacy_id, new_id)` pairs for legacy records
/// that collided with another driver's reserved default slot.
pub(super) fn derive_with_remaps(records: &[Value]) -> (Derived, super::IdRemaps) {
    let explicit: Vec<(usize, StoredInstance)> = records
        .iter()
        .enumerate()
        .filter_map(|(index, record)| Some((index, serde_json::from_value(record.clone()).ok()?)))
        .collect();
    let reserved: Vec<&str> = Driver::ALL
        .iter()
        .filter_map(|d| d.default_slot())
        .collect();
    let mut used: Vec<String> = reserved.iter().map(|id| (*id).to_owned()).collect();
    used.extend(
        records
            .iter()
            .filter_map(|record| record["id"].as_str().map(str::to_owned)),
    );
    let mut derived = Vec::new();
    let mut remapped = Vec::new();
    for driver in Driver::ALL {
        let slot = driver.default_slot();
        let own = explicit
            .iter()
            .find(|(_, i)| i.driver == driver && Some(i.id.as_str()) == slot);
        match (own, slot) {
            (Some((index, stored)), _) => derived.push((
                Some(*index),
                Instance::from_stored(stored.clone(), stored.id.clone()),
            )),
            (None, Some(id)) => derived.push((None, Instance::slot(driver, id))),
            (None, None) => {}
        }
        for (index, stored) in explicit.iter().filter(|(_, i)| i.driver == driver) {
            if own.is_some_and(|(own, _)| own == index) {
                continue;
            }
            // A legacy record under another driver's default id moves off it.
            let id = if reserved.contains(&stored.id.as_str()) {
                let mut id = available_id(driver, &stored.display_name, &used);
                if id.is_empty() {
                    id = available_id(driver, "legacy", &used);
                }
                used.push(id.clone());
                remapped.push((stored.id.clone(), id.clone()));
                id
            } else {
                stored.id.clone()
            };
            derived.push((Some(*index), Instance::from_stored(stored.clone(), id)));
        }
    }
    (derived, remapped)
}

/// The variables of an instance as the settings page and the file accept them.
pub fn check_environment<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<(), Refused> {
    let mut seen = Vec::new();
    for name in names {
        let start = name.as_bytes().first();
        if !start.is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(Refused::notice(
                "assistant.invalidEnvironmentName",
                &[("name", name)],
            ));
        }
        // Windows does not tell variables apart by case.
        let key = if cfg!(windows) {
            name.to_ascii_uppercase()
        } else {
            name.to_owned()
        };
        if seen.contains(&key) {
            return Err(Refused::notice(
                "assistant.duplicateEnvironmentName",
                &[("name", name)],
            ));
        }
        seen.push(key);
    }
    Ok(())
}

/// Trims and checks what `ASSISTANT_INSTANCES_SCHEMA` and `storeInstance` do.
fn normalize(instance: &mut Instance) -> Result<(), Refused> {
    let reserved = Driver::ALL
        .iter()
        .any(|d| *d != instance.driver && d.default_slot() == Some(instance.id.as_str()));
    if !valid_id(&instance.id) || reserved {
        return Err(Refused::notice("assistant.invalidInstanceId", &[]));
    }
    for (slug, name) in &instance.custom_models {
        if !model_text_fits(slug) || !name.as_deref().is_none_or(model_text_fits) {
            return Err(Refused::notice("assistant.customModelTooLong", &[]));
        }
    }
    normalize_fields(instance);
    if instance.driver != Driver::Codex && instance.shadow_home_path.is_some() {
        return Err(Refused::notice(
            "dialogs.agentAssistant.shadowCodexOnly",
            &[("label", &instance.display_name)],
        ));
    }
    check_environment(instance.environment.iter().map(|e| e.name.as_str()))
}

pub(super) fn normalize_fields(instance: &mut Instance) {
    instance.display_name = match instance.display_name.trim() {
        "" => instance.driver.label().into(),
        name => name.into(),
    };
    instance.accent_color = instance.accent_color.as_deref().and_then(accent);
    for path in [
        &mut instance.binary_path,
        &mut instance.home_path,
        &mut instance.shadow_home_path,
    ] {
        *path = path
            .take()
            .map(|p| p.to_string_lossy().trim().to_owned())
            .filter(|p| !p.is_empty())
            .map(Into::into);
    }
    let mut models: Vec<(String, Option<String>)> = Vec::new();
    for (slug, name) in instance.custom_models.drain(..) {
        let slug = slug.trim().to_owned();
        let name = name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty() && *n != slug);
        if !slug.is_empty() && !models.iter().any(|(known, _)| *known == slug) {
            models.push((slug, name));
        }
    }
    instance.custom_models = models;
    let mut hidden: Vec<String> = Vec::new();
    for id in instance.hidden_models.drain(..) {
        let id = id.trim().to_owned();
        if !id.is_empty() && !hidden.contains(&id) {
            hidden.push(id);
        }
    }
    instance.hidden_models = hidden;
}

fn put(record: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    match value {
        Some(value) => {
            record.insert(key.into(), value);
        }
        None => {
            record.remove(key);
        }
    }
}

/// Known fields of a stored item; `None` removes one.
type Fields<'a> = Vec<(&'a str, Option<Value>)>;

/// The items of `key` rebuilt over the stored ones with the same `name`, so
/// what else such an item holds is kept.
fn put_items(record: &mut Map<String, Value>, key: &str, name: &str, items: Vec<(&str, Fields)>) {
    let stored: Vec<Map<String, Value>> = record
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_object().cloned())
        .collect();
    let items: Vec<Value> = items
        .into_iter()
        .map(|(id, fields)| {
            let mut item = stored
                .iter()
                .rev()
                .find(|item| item.get(name).and_then(Value::as_str) == Some(id))
                .cloned()
                .unwrap_or_default();
            item.insert(name.into(), json!(id));
            for (field, value) in fields {
                put(&mut item, field, value);
            }
            Value::Object(item)
        })
        .collect();
    put(record, key, (!items.is_empty()).then_some(json!(items)));
}

/// Writes what this build knows of `instance` over its record.
fn describe(instance: &Instance, record: &mut Map<String, Value>) {
    let path =
        |path: &Option<std::path::PathBuf>| path.as_ref().map(|p| json!(p.to_string_lossy()));
    let secret = instance.launch_args_secret;
    record.insert("id".into(), json!(instance.id));
    record.insert("driver".into(), json!(instance.driver.id()));
    record.insert("displayName".into(), json!(instance.display_name));
    record.insert("enabled".into(), json!(instance.enabled));
    put(
        record,
        "accentColor",
        instance.accent_color.as_ref().map(|c| json!(c)),
    );
    put(record, "binaryPath", path(&instance.binary_path));
    put(record, "homePath", path(&instance.home_path));
    put(record, "shadowHomePath", path(&instance.shadow_home_path));
    let arguments = instance
        .launch_args
        .as_ref()
        .filter(|a| !a.is_empty() && !secret);
    put(record, "launchArgs", arguments.map(|a| json!(a)));
    put(record, "launchArgsSecret", secret.then_some(json!(true)));
    if !secret {
        record.remove("launchArgsEncrypted");
    }
    let environment = instance
        .environment
        .iter()
        .map(|entry| {
            let value = (!entry.secret).then(|| json!(entry.value.as_deref().unwrap_or_default()));
            let mut fields = vec![("secret", Some(json!(entry.secret))), ("value", value)];
            if !entry.legacy_blob {
                fields.push(("encrypted", None));
                fields.push(("needsReauthorization", None));
            }
            (entry.name.as_str(), fields)
        })
        .collect();
    put_items(record, "environment", "name", environment);
    let models = instance
        .custom_models
        .iter()
        .map(|(slug, name)| {
            (
                slug.as_str(),
                vec![("name", name.as_ref().map(|n| json!(n)))],
            )
        })
        .collect();
    put_items(record, "customModels", "slug", models);
    let hidden = &instance.hidden_models;
    put(
        record,
        "hiddenModels",
        (!hidden.is_empty()).then(|| json!(hidden)),
    );
}

fn write(profile: &Path, file: &Value) -> Result<(), Refused> {
    let bytes = serde_json::to_vec_pretty(file).map_err(|e| Refused::Io(e.to_string()))?;
    fsio::write_atomic(&store_path(profile), &bytes).map_err(|e| Refused::Io(e.to_string()))
}

fn open(profile: &Path) -> Result<Value, Refused> {
    read(profile).map_err(|_| Refused::notice("dialogs.agentAssistant.storeUnsupported", &[]))
}

pub fn unknown(id: &str) -> Refused {
    Refused::notice(
        "dialogs.agentAssistant.instanceNotConfigured",
        &[("id", id)],
    )
}

fn secret_fields(instance: &Instance) -> Vec<String> {
    let arguments = instance.launch_args_secret.then(|| LAUNCH_ARGS.to_owned());
    let variables = instance.environment.iter().filter(|e| e.secret);
    variables
        .map(|e| env_field(&e.name))
        .chain(arguments)
        .collect()
}

/// Accounts with secret values of the old app, which this app cannot read. The reader is told once.
pub struct UnreadSecrets {
    store: Store,
    ids: Vec<String>,
    names: Vec<String>,
}

impl UnreadSecrets {
    pub fn find(profile: &Path) -> Option<Self> {
        let super::Load::Ok(instances) = super::load(profile) else {
            return None;
        };
        // Only the references are read, never the credential service.
        let store = references(profile);
        let (mut ids, mut names) = (Vec::new(), Vec::new());
        for instance in instances.iter().filter(|i| i.enabled) {
            let variables = instance.environment.iter().filter(|e| e.legacy_blob);
            let mut fields: Vec<_> = variables.map(|e| env_field(&e.name)).collect();
            if instance.launch_args_secret && instance.launch_args_blob {
                fields.push(LAUNCH_ARGS.to_owned());
            }
            match store.awaits_values(&instance.id, &fields) {
                Ok(true) => {
                    ids.push(instance.id.clone());
                    names.push(instance.label());
                }
                Ok(false) => {}
                Err(error) => {
                    stderr_line!("evb-viewer-next: assistant secrets: {error}");
                    return None;
                }
            }
        }
        (!ids.is_empty()).then_some(Self { store, ids, names })
    }

    pub fn notice(&self, strings: &Strings) -> String {
        strings.text("errors.workspace.secretsNotCarried").replace(
            "{accounts}",
            &format!("\u{2068}{}\u{2069}", self.names.join(", ")),
        )
    }

    /// Called once the notice is on screen.
    pub fn told(self) {
        if let Err(error) = self.store.told(self.ids) {
            stderr_line!("evb-viewer-next: assistant secrets are told again: {error}");
        }
    }
}

/// New values of secret fields, by credential field.
pub type Values = Vec<(String, String)>;

/// The credential fields of `before` that are secret no more in `after`: they lose their value.
pub fn dropped_fields(before: &Instance, after: &Instance) -> Vec<String> {
    let kept = secret_fields(after);
    let mut fields = secret_fields(before);
    fields.retain(|field| !kept.contains(field));
    fields
}

/// Stores new values. This goes before the change of the file: if the credential service refuses one,
/// the file does not change. Like every function here that takes the `Store`, it can wait for the
/// credential service, so it is not for the UI thread.
pub fn set_values(secrets: &Store, id: &str, values: &Values) -> Result<(), Refused> {
    for (field, value) in values {
        secrets.set(id, field, value)?;
    }
    Ok(())
}

/// Removes the values of `fields`, after the change of the file that dropped them.
pub fn revoke_fields(secrets: &Store, id: &str, fields: &[String]) -> Result<(), Refused> {
    let mut result = Ok(());
    for field in fields {
        if secrets.revoke(id, field).is_err() {
            result = Err(Refused::SecretNotRemoved);
        }
    }
    result
}

fn write_instance(
    profile: &Path,
    mut file: Value,
    index: Option<usize>,
    instance: &Instance,
) -> Result<(), Refused> {
    let list = file["instances"].as_array_mut().expect("read checks it");
    let index = index.unwrap_or_else(|| {
        list.push(json!({}));
        list.len() - 1
    });
    describe(
        instance,
        list[index].as_object_mut().expect("a derived record"),
    );
    write(profile, &file)
}

fn added(profile: &Path, instance: &mut Instance) -> Result<Value, Refused> {
    let file = open(profile)?;
    normalize(instance)?;
    let taken = records(&file)
        .iter()
        .any(|record| record["id"] == instance.id.as_str());
    if taken
        || derive(records(&file))
            .iter()
            .any(|(_, i)| i.id == instance.id)
    {
        return Err(Refused::notice("assistant.invalidInstanceId", &[]));
    }
    Ok(file)
}

/// Why `put_add` would refuse the instance now.
pub fn check_add(profile: &Path, mut instance: Instance) -> Result<(), Refused> {
    added(profile, &mut instance).map(|_| ())
}

/// Adds an instance to the file (`createInstance`). Its values are stored by then.
pub fn put_add(profile: &Path, mut instance: Instance) -> Result<(), Refused> {
    let file = added(profile, &mut instance)?;
    write_instance(profile, file, None, &instance)
}

struct Edited {
    file: Value,
    index: Option<usize>,
    before: Instance,
    after: Instance,
}

fn edited(profile: &Path, id: &str, change: impl FnOnce(&mut Instance)) -> Result<Edited, Refused> {
    let file = open(profile)?;
    let (index, before) = derive(records(&file))
        .into_iter()
        .find(|(_, i)| i.id == id)
        .ok_or_else(|| unknown(id))?;
    if index.is_none() && records(&file).iter().any(|record| record["id"] == id) {
        // The slot has a record that this build does not understand.
        return Err(Refused::notice(
            "dialogs.agentAssistant.storeUnsupported",
            &[],
        ));
    }
    let mut after = before.clone();
    change(&mut after);
    after.id = before.id.clone();
    after.driver = before.driver;
    after.customized = true;
    normalize(&mut after)?;
    Ok(Edited {
        file,
        index,
        before,
        after,
    })
}

/// Why `put_edit` would refuse the change now.
pub fn check_edit(
    profile: &Path,
    id: &str,
    change: impl FnOnce(&mut Instance),
) -> Result<(), Refused> {
    edited(profile, id, change).map(|_| ())
}

/// Changes one instance as the file has it now. Returns it before and after. The references of fields
/// that are secret no more are retired first, so no later start can use their values.
pub fn put_edit(
    profile: &Path,
    id: &str,
    change: impl FnOnce(&mut Instance),
) -> Result<(Instance, Instance), Refused> {
    let edited = edited(profile, id, change)?;
    let dropped = dropped_fields(&edited.before, &edited.after);
    if !dropped.is_empty() {
        references(profile).retire_fields(id, &dropped)?;
    }
    write_instance(profile, edited.file, edited.index, &edited.after)?;
    Ok((edited.before, edited.after))
}

/// The references of secrets alone: whatever needs the credential service fails.
pub fn references(profile: &Path) -> Store {
    Store::open(profile, Box::new(secrets::Absent))
}

/// Deletes an instance's record and retires its secrets, which `Store::forget` then deletes. A
/// default slot is then what it was before any change: that is Reset.
pub fn put_remove(profile: &Path, id: &str) -> Result<(), Refused> {
    let mut file = open(profile)?;
    let index = derive(records(&file))
        .into_iter()
        .find(|(_, i)| i.id == id)
        .and_then(|(index, _)| index)
        .ok_or_else(|| unknown(id))?;
    references(profile).retire(id)?;
    file["instances"]
        .as_array_mut()
        .expect("read checks it")
        .remove(index);
    write(profile, &file)
}

/// The steps of `assistant::runtime` for one change, all on one thread.
#[cfg(test)]
pub mod whole {
    use super::*;

    pub fn add(
        profile: &Path,
        secrets: &Store,
        instance: Instance,
        values: &Values,
    ) -> Result<(), Refused> {
        check_add(profile, instance.clone())?;
        secrets.forget(&instance.id)?;
        set_values(secrets, &instance.id, values)?;
        put_add(profile, instance)
    }

    pub fn edit(
        profile: &Path,
        secrets: &Store,
        id: &str,
        values: &Values,
        change: impl Fn(&mut Instance),
    ) -> Result<(Instance, Instance), Refused> {
        check_edit(profile, id, &change)?;
        set_values(secrets, id, values)?;
        let (before, after) = put_edit(profile, id, change)?;
        revoke_fields(secrets, id, &dropped_fields(&before, &after))?;
        Ok((before, after))
    }

    pub fn remove(profile: &Path, secrets: &Store, id: &str) -> Result<(), Refused> {
        put_remove(profile, id)?;
        secrets.forget(id).map_err(|_| Refused::SecretNotRemoved)
    }
}
