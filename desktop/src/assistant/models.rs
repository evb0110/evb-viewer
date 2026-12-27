//! Each instance's model catalog and the user's choice in it (section 12.1,
//! provider setup row). The catalog is what the installed CLI reports,
//! normalized as `assistantModelCatalog.ts`, `claudeAgentSdkAssistant.ts` and
//! `piInstanceRuntime.ts` normalize it, with legacy status and Claude's
//! default effort from T3 Code's bundled manifest, the same file Electron
//! reads. An instance's `customModels` join it and `hiddenModels` leave it.
//! The choice resolves as `resolveSelection` does: a model the catalog no
//! longer lists falls back to its default, and an effort or speed reaches a
//! provider only when the chosen model reports it.
use super::providers::Driver;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::LazyLock,
};

#[derive(Clone, Debug, PartialEq)]
pub struct Effort {
    pub id: String,
    pub label: String,
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Model {
    pub id: String,
    pub label: String,
    pub is_default: bool,
    pub is_legacy: bool,
    pub is_custom: bool,
    /// Claude's resolved release, which marks the `default` pointer's target.
    pub resolved: Option<String>,
    /// `None` when the provider reports no effort support for the model.
    pub efforts: Option<Vec<Effort>>,
    pub default_effort: Option<String>,
    /// Service tiers (Codex) or `fast` (Claude Fast mode).
    pub tiers: Vec<String>,
}

/// Electron's starting effort and speed (`ASSISTANT_DEFAULT_EFFORT`, `standard`).
pub const DEFAULT_EFFORT: &str = "medium";

/// The user's choice for one instance, persisted in Next's own profile (W38).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Choice {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub fast: bool,
}

/// Persisted assistant model choices and favorites in `<profile>/assistant/preferences.json` (W38).
/// Stored strictly under Next's profile directory (D29).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Preferences {
    pub version: u32,
    /// The provider instance the user chose last.
    pub selected: Option<String>,
    /// The one chosen last was removed. Another account can get its id, so only the user chooses the
    /// next one.
    pub choose_again: bool,
    /// True once `selected` was explicitly chosen or migrated after legacy colliding IDs were checked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub selected_confirmed: bool,
    pub choices: HashMap<String, Choice>,
    pub favorites: HashMap<String, Vec<String>>,
    /// False when an existing file could not be read, parsed, or recognized, so later choices
    /// stay in memory only and never overwrite it.
    #[serde(skip)]
    writable: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            version: 1,
            selected: None,
            choose_again: false,
            selected_confirmed: false,
            choices: HashMap::new(),
            favorites: HashMap::new(),
            writable: true,
        }
    }
}

impl Preferences {
    pub fn path(profile: &Path) -> PathBuf {
        profile.join("assistant").join("preferences.json")
    }

    pub fn writable(&self) -> bool {
        self.writable
    }

    pub fn load(profile: &Path) -> Self {
        let path = Self::path(profile);
        let read = |path: &Path| -> std::io::Result<Self> {
            let meta = path.symlink_metadata()?;
            if !meta.is_file() {
                return Err(crate::store::fsio::invalid("invalid assistant preferences"));
            }
            let bytes = std::fs::read(path)?;
            let mut prefs = serde_json::from_slice::<Self>(&bytes)
                .map_err(|error| crate::store::fsio::invalid(error.to_string()))?;
            if prefs.version != 1 {
                return Err(crate::store::fsio::invalid(
                    "unsupported assistant preferences version",
                ));
            }
            for list in prefs.favorites.values_mut() {
                list.retain(|id| !id.trim().is_empty());
            }
            Ok(prefs)
        };
        match read(&path) {
            Ok(prefs) => prefs,
            Err(error) if crate::store::fsio::is_missing(&error) => Self::default(),
            Err(error) => {
                stderr_line!("evb-viewer-next: cannot read assistant preferences: {error}");
                Self {
                    writable: false,
                    ..Self::default()
                }
            }
        }
    }

    pub fn save(&self, profile: &Path) -> std::io::Result<()> {
        if !self.writable {
            return Err(std::io::Error::other(
                "assistant preferences cannot be saved after a load error",
            ));
        }
        let dir = profile.join("assistant");
        crate::store::fsio::ensure_dir(&dir)?;
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        crate::store::fsio::write_atomic(&Self::path(profile), &bytes)
    }

    /// Adds the chosen provider, choices and favourites in `from` that `profile` lacks. `None` when either file
    /// cannot be read.
    pub(crate) fn merge(from: &Path, profile: &Path) -> std::io::Result<Option<bool>> {
        let (source, mut merged) = (Self::load(from), Self::load(profile));
        if !source.writable || !merged.writable {
            return Ok(None);
        }
        let before = merged.clone();
        if merged.selected.is_none() && !merged.choose_again {
            merged.selected = source.selected;
            merged.choose_again = source.choose_again;
            merged.selected_confirmed = source.selected_confirmed;
        }
        for (instance, choice) in source.choices {
            merged.choices.entry(instance).or_insert(choice);
        }
        for (instance, models) in source.favorites {
            let known = merged.favorites.entry(instance).or_default();
            for model in models {
                if !known.contains(&model) {
                    known.push(model);
                }
            }
        }
        if merged == before {
            return Ok(Some(false));
        }
        merged.save(profile)?;
        Ok(Some(true))
    }

    pub fn is_favorite(
        favorites: &HashMap<String, Vec<String>>,
        instance_id: &str,
        model_id: &str,
    ) -> bool {
        favorites
            .get(instance_id)
            .is_some_and(|list| list.iter().any(|id| id == model_id))
    }

    pub fn toggle_favorite(
        favorites: &mut HashMap<String, Vec<String>>,
        instance_id: &str,
        model_id: &str,
    ) -> bool {
        let list = favorites.entry(instance_id.to_owned()).or_default();
        if let Some(index) = list.iter().position(|id| id == model_id) {
            list.remove(index);
            if list.is_empty() {
                favorites.remove(instance_id);
            }
            false
        } else {
            list.push(model_id.to_owned());
            true
        }
    }
}

/// What one turn passes to its provider.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Codex: the service tier. Claude: `fast` for Fast mode.
    pub tier: Option<String>,
}

fn effort_label(id: &str) -> String {
    match id {
        "none" => "None".into(),
        "minimal" => "Minimal".into(),
        "off" => "Off".into(),
        "low" => "Low".into(),
        "medium" => "Medium".into(),
        "high" => "High".into(),
        "xhigh" => "Extra High".into(),
        "max" => "Max".into(),
        other => other
            .split(['-', '_', ' '])
            .filter(|s| !s.is_empty())
            .map(|s| {
                let mut c = s.chars();
                c.next()
                    .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn effort_id(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim();
    (!text.is_empty() && text.len() <= 80).then(|| text.to_owned())
}

fn text(value: &Value, key: &str) -> Option<String> {
    value[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

static MANIFEST: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../packages/contracts/t3ModelManifest.json"
    ))
    .expect("valid model manifest")
});

/// `describeManifestModel`: (legacy, default effort) of a reported model.
fn manifest(driver: Driver, id: &str) -> Option<(bool, Option<String>)> {
    let key = match driver {
        Driver::Codex => "codex",
        Driver::Claude => "claudeAgent",
        Driver::Pi => "pi",
    };
    let provider = &MANIFEST["providers"][key];
    let mut wanted = id.trim().to_lowercase();
    if wanted.ends_with(']')
        && let Some(open) = wanted.rfind('[')
    {
        wanted.truncate(open);
    }
    if let Some((head, tail)) = wanted.rsplit_once('-')
        && tail.len() == 8
        && tail.bytes().all(|b| b.is_ascii_digit())
    {
        wanted = head.to_owned();
    }
    let models = provider["models"].as_array()?;
    let model = models
        .iter()
        .find(|m| {
            m["slug"]
                .as_str()
                .is_some_and(|s| s.to_lowercase() == wanted)
        })
        .or_else(|| {
            models.iter().find(|m| {
                m["aliases"].as_array().is_some_and(|a| {
                    a.iter()
                        .any(|x| x.as_str().is_some_and(|s| s.to_lowercase() == wanted))
                })
            })
        })?;
    let effort = model["profile"].as_str().and_then(|profile| {
        provider["profiles"][profile]["capabilities"]["optionDescriptors"]
            .as_array()?
            .iter()
            .find(|d| d["id"] == "effort")?["options"]
            .as_array()?
            .iter()
            .find(|o| o["isDefault"] == true)?["id"]
            .as_str()
            .map(str::to_owned)
    });
    Some((model["status"] == "legacy", effort))
}

fn dedupe(models: Vec<Model>) -> Vec<Model> {
    let mut seen = std::collections::HashSet::new();
    models
        .into_iter()
        .filter(|m| seen.insert(m.id.clone()))
        .collect()
}

/// One page of Codex `model/list` (`normalizeCodexModelListResponse`).
pub fn codex(page: &Value) -> Option<Vec<Model>> {
    let data = page["data"].as_array()?;
    let models = data
        .iter()
        .filter(|raw| raw.is_object() && raw["hidden"] != true)
        .filter_map(|raw| {
            let id = text(raw, "model").or_else(|| text(raw, "id"))?;
            let default_effort = effort_id(&raw["defaultReasoningEffort"]);
            let raw_efforts = raw["supportedReasoningEfforts"]
                .as_array()
                .or_else(|| raw["reasoningEfforts"].as_array());
            let efforts = raw_efforts.map(|list| {
                let mut seen = std::collections::HashSet::new();
                list.iter()
                    .filter_map(|e| {
                        let id = if e.is_object() {
                            [&e["reasoningEffort"], &e["id"], &e["value"]]
                                .into_iter()
                                .find(|v| !v.is_null())
                                .and_then(effort_id)
                        } else {
                            effort_id(e)
                        }?;
                        seen.insert(id.clone()).then(|| Effort {
                            label: text(e, "label")
                                .or_else(|| text(e, "name"))
                                .unwrap_or_else(|| effort_label(&id)),
                            is_default: e["isDefault"] == true
                                || default_effort.as_deref() == Some(id.as_str()),
                            id,
                        })
                    })
                    .collect()
            });
            let tiers_raw = raw["serviceTiers"]
                .as_array()
                .or_else(|| raw["additionalSpeedTiers"].as_array());
            let mut tiers: Vec<String> = Vec::new();
            for tier in tiers_raw.into_iter().flatten() {
                let id = tier
                    .as_str()
                    .map(|s| s.trim().to_owned())
                    .or_else(|| text(tier, "id"))
                    .or_else(|| text(tier, "value"))
                    .filter(|s| !s.is_empty());
                if let Some(id) = id
                    && !tiers.contains(&id)
                {
                    tiers.push(id);
                }
            }
            Some(Model {
                label: text(raw, "displayName").unwrap_or_else(|| id.clone()),
                is_legacy: manifest(Driver::Codex, &id).is_some_and(|m| m.0),
                is_default: raw["isDefault"] == true,
                efforts,
                default_effort,
                tiers,
                id,
                ..Model::default()
            })
        })
        .collect();
    Some(dedupe(models))
}

/// "Claude Opus 5.6" from `claude-opus-5-6-20261101[1m]` (`labelClaudeSdkModel`).
fn claude_label(id: &str, resolved: &str, display: &str) -> String {
    let fallback = if display.is_empty() { id } else { display };
    let qualifier = display
        .rfind(" (")
        .filter(|_| display.ends_with(')'))
        .map(|i| &display[i + 1..]);
    let mut core = resolved;
    if core.ends_with(']') {
        match core.rfind('[') {
            Some(i) => core = &core[..i],
            None => return fallback.into(),
        }
    }
    let Some(rest) = core.strip_prefix("claude-") else {
        return fallback.into();
    };
    let mut parts: Vec<&str> = rest.split('-').collect();
    if parts
        .last()
        .is_some_and(|p| p.len() == 8 && p.bytes().all(|b| b.is_ascii_digit()))
    {
        parts.pop();
    }
    let numeric = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let (family, major, minor) = match parts.as_slice() {
        [f, m] if numeric(m) => (*f, *m, None),
        [f, m, n] if numeric(m) && numeric(n) && n.len() <= 2 => (*f, *m, Some(*n)),
        _ => return fallback.into(),
    };
    if family.is_empty() || !family.bytes().all(|b| b.is_ascii_lowercase()) {
        return fallback.into();
    }
    let mut name = family[..1].to_uppercase() + &family[1..] + " " + major;
    if let Some(minor) = minor {
        name = format!("{name}.{minor}");
    }
    match qualifier {
        Some(q) => format!("Claude {name} {q}"),
        None => format!("Claude {name}"),
    }
}

/// The `models` of Claude's `initialize` response (`normalizeClaudeSdkModelList`).
pub fn claude(raw: &Value) -> Vec<Model> {
    let mut models: Vec<Model> = Vec::new();
    let mut pointer: Option<Model> = None;
    for raw in raw.as_array().into_iter().flatten() {
        let Some(id) = text(raw, "value") else {
            continue;
        };
        if models.iter().any(|m| m.id == id) || pointer.as_ref().is_some_and(|p| p.id == id) {
            continue;
        }
        let resolved = text(raw, "resolvedModel");
        let display = text(raw, "displayName").unwrap_or_default();
        let known = manifest(Driver::Claude, resolved.as_deref().unwrap_or(&id));
        let efforts = (raw["supportsEffort"] != false)
            .then(|| raw["supportedEffortLevels"].as_array())
            .flatten()
            .map(|levels| {
                let default = known.as_ref().and_then(|k| k.1.clone());
                let mut out: Vec<Effort> = Vec::new();
                for id in levels.iter().filter_map(effort_id) {
                    if !out.iter().any(|e| e.id == id) {
                        out.push(Effort {
                            label: effort_label(&id),
                            is_default: default.as_deref() == Some(id.as_str()),
                            id,
                        });
                    }
                }
                out
            });
        let model = Model {
            label: claude_label(&id, resolved.as_deref().unwrap_or_default(), &display),
            is_legacy: known.as_ref().is_some_and(|k| k.0),
            resolved,
            efforts,
            tiers: if raw["supportsFastMode"] == true {
                vec!["fast".into()]
            } else {
                Vec::new()
            },
            id: id.clone(),
            ..Model::default()
        };
        if id == "default" {
            pointer = Some(model);
        } else {
            models.push(model);
        }
    }
    if let Some(pointer) = pointer {
        match models
            .iter_mut()
            .find(|m| m.resolved.is_some() && m.resolved == pointer.resolved)
        {
            Some(target) => target.is_default = true,
            None => models.insert(
                0,
                Model {
                    is_default: true,
                    ..pointer
                },
            ),
        }
    }
    models
}

const PI_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

fn pi_levels(model: &Value) -> Vec<&'static str> {
    if model["reasoning"] != true {
        return Vec::new();
    }
    match model["thinkingLevelMap"].as_object() {
        Some(map) => PI_LEVELS
            .into_iter()
            .filter(|level| match map.get(*level) {
                Some(Value::Null) => false,
                Some(Value::String(s)) => !s.trim().is_empty(),
                None => *level != "xhigh" && *level != "max",
                Some(_) => false,
            })
            .collect(),
        None => vec!["off", "minimal", "low", "medium", "high"],
    }
}

fn pi_clamp(input: Option<&str>, available: &[&'static str]) -> Option<&'static str> {
    let first = available.first().copied();
    let Some(input) = input else {
        return first;
    };
    if let Some(exact) = available.iter().find(|l| **l == input) {
        return Some(exact);
    }
    let Some(at) = PI_LEVELS.iter().position(|l| *l == input) else {
        return first;
    };
    PI_LEVELS[at + 1..]
        .iter()
        .chain(PI_LEVELS[..at].iter().rev())
        .find(|l| available.contains(l))
        .copied()
        .or(first)
}

/// Pi's `get_available_models` with its `get_state` (`normalizePiModels`).
pub fn pi(models: &Value, state: &Value) -> Option<Vec<Model>> {
    let raw = models["models"].as_array()?;
    let active = match (
        state["model"]["provider"].as_str(),
        state["model"]["id"].as_str(),
    ) {
        (Some(p), Some(i)) => Some(format!("{p}/{i}")),
        _ => None,
    };
    let thinking = state["thinkingLevel"].as_str();
    let mut out: Vec<Model> = Vec::new();
    for entry in raw.iter().filter(|e| e.is_object()) {
        let (Some(provider), Some(id)) = (text(entry, "provider"), text(entry, "id")) else {
            continue;
        };
        let slug = format!("{provider}/{id}");
        if out.iter().any(|m| m.id == slug) {
            continue;
        }
        let levels = pi_levels(entry);
        let is_default = active.as_deref() == Some(slug.as_str());
        let default_effort = pi_clamp(if is_default { thinking } else { Some("medium") }, &levels)
            .filter(|_| !levels.is_empty());
        out.push(Model {
            label: text(entry, "name").unwrap_or_else(|| slug.clone()),
            is_default,
            efforts: (!levels.is_empty()).then(|| {
                levels
                    .iter()
                    .map(|l| Effort {
                        id: (*l).into(),
                        label: effort_label(l),
                        is_default: false,
                    })
                    .collect()
            }),
            default_effort: default_effort.map(str::to_owned),
            id: slug,
            ..Model::default()
        });
    }
    if !out.iter().any(|m| m.is_default)
        && let Some(first) = out.first_mut()
    {
        first.is_default = true;
    }
    Some(out)
}

/// `mergeInstanceModels` then `visibleModelsOf`.
pub fn merge(
    reported: Vec<Model>,
    custom: &[(String, Option<String>)],
    hidden: &[String],
) -> Vec<Model> {
    let mut models: Vec<Model> = reported
        .into_iter()
        .map(|mut m| {
            if let Some((_, name)) = custom.iter().find(|(slug, _)| *slug == m.id) {
                m.is_custom = true;
                if let Some(name) = name.as_ref().filter(|n| !n.trim().is_empty()) {
                    m.label = name.trim().into();
                }
            }
            m
        })
        .collect();
    for (slug, name) in custom {
        if !models.iter().any(|m| &m.id == slug) {
            models.push(Model {
                id: slug.clone(),
                label: name
                    .as_ref()
                    .map(|n| n.trim())
                    .filter(|n| !n.is_empty())
                    .unwrap_or(slug)
                    .into(),
                is_custom: true,
                ..Model::default()
            });
        }
    }
    models.retain(|m| m.is_custom || !hidden.contains(&m.id));
    models
}

/// `resolveSelection` for one instance's catalog, then each driver's compile
/// step: what the turn passes to the provider.
/// `choice` as it was made, while the provider has not said which models it has. It was made from such a
/// list, and the custom models alone would put another model in its place.
pub fn unresolved(driver: super::providers::Driver, choice: &Choice) -> Settings {
    use super::providers::Driver;
    let tier = match driver {
        Driver::Codex => Some("priority"),
        Driver::Claude => Some("fast"),
        Driver::Pi => None,
    };
    Settings {
        model: choice.model.clone(),
        effort: choice.effort.clone(),
        tier: tier.filter(|_| choice.fast).map(str::to_owned),
    }
}

pub fn resolve(models: &[Model], choice: &Choice) -> Settings {
    if models.is_empty() {
        // Unknown catalog: the provider's own default, as before a probe.
        return Settings {
            model: choice.model.clone(),
            ..Settings::default()
        };
    }
    let model = choice
        .model
        .as_ref()
        .and_then(|id| models.iter().find(|m| &m.id == id))
        .or_else(|| models.iter().find(|m| m.is_default))
        .unwrap_or(&models[0]);
    let requested = choice.effort.as_deref().unwrap_or(DEFAULT_EFFORT);
    let effort = model
        .efforts
        .as_ref()
        .filter(|e| !e.is_empty())
        .map(|efforts| {
            if efforts.iter().any(|e| e.id == requested) {
                requested.to_owned()
            } else {
                model
                    .default_effort
                    .clone()
                    .filter(|d| efforts.iter().any(|e| &e.id == d))
                    .or_else(|| efforts.iter().find(|e| e.is_default).map(|e| e.id.clone()))
                    .unwrap_or_else(|| efforts[0].id.clone())
            }
        });
    let tier = choice
        .fast
        .then(|| {
            model
                .tiers
                .iter()
                .find(|t| matches!(t.as_str(), "priority" | "fast"))
                .cloned()
        })
        .flatten();
    Settings {
        model: Some(model.id.clone()),
        effort,
        tier,
    }
}

/// The model a choice lands on, for the panel.
pub fn chosen<'a>(models: &'a [Model], choice: &Choice) -> Option<&'a Model> {
    let id = resolve(models, choice).model?;
    models.iter().find(|m| m.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_catalog_keeps_efforts_tiers_and_manifest_legacy_status() {
        let page = json!({"data": [
            {"model": "gpt-6.2-sol", "displayName": "GPT-6.2 Sol", "isDefault": true,
             "supportedReasoningEfforts": [{"reasoningEffort": "low"}, {"reasoningEffort": "medium"}, {"reasoningEffort": "high"}, {"reasoningEffort": "low"}],
             "defaultReasoningEffort": "medium", "serviceTiers": [{"id": "priority", "name": "Fast"}, "priority"]},
            {"model": "gpt-hidden", "hidden": true},
            {"id": "plain"},
            {"id": "plain"}
        ]});
        let models = codex(&page).unwrap();
        assert_eq!(models.len(), 2);
        let sol = &models[0];
        assert!(sol.is_default && !sol.is_legacy);
        let efforts = sol.efforts.as_ref().unwrap();
        assert_eq!(
            efforts.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["low", "medium", "high"]
        );
        assert!(efforts[1].is_default && efforts[1].label == "Medium");
        assert_eq!(sol.tiers, ["priority"]);
        assert_eq!(models[1].label, "plain");
        assert!(models[1].efforts.is_none());
        assert!(codex(&json!({"nope": 1})).is_none());
    }

    #[test]
    fn claude_catalog_labels_releases_and_folds_the_default_pointer() {
        let raw = json!([
            {"value": "default", "displayName": "Default", "resolvedModel": "claude-opus-5-6"},
            {"value": "opus", "displayName": "Opus", "resolvedModel": "claude-opus-5-6",
             "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"], "supportsFastMode": true},
            {"value": "opus[1m]", "displayName": "Opus (1M context)", "resolvedModel": "claude-opus-5-6-20261101[1m]",
             "supportsEffort": false, "supportedEffortLevels": ["low"]},
            {"value": "haiku", "displayName": "Haiku"}
        ]);
        let models = claude(&raw);
        assert_eq!(
            models.iter().map(|m| m.label.as_str()).collect::<Vec<_>>(),
            ["Claude Opus 5.6", "Claude Opus 5.6 (1M context)", "Haiku"]
        );
        assert!(models[0].is_default);
        assert_eq!(models[0].tiers, ["fast"]);
        // T3 Code's manifest gives Opus 5.6 its default reasoning level.
        let efforts = models[0].efforts.as_ref().unwrap();
        assert!(efforts.iter().any(|e| e.id == "medium" && e.is_default));
        assert!(models[1].efforts.is_none());
    }

    #[test]
    fn pi_catalog_offers_thinking_levels_the_model_maps() {
        let models = json!({"models": [
            {"provider": "openai", "id": "gpt-test", "name": "GPT Test", "reasoning": true},
            {"provider": "local", "id": "tiny", "reasoning": false},
            {"provider": "x", "id": "deep", "reasoning": true, "thinkingLevelMap": {"off": null, "low": "l", "xhigh": "x"}}
        ]});
        let state = json!({"model": {"provider": "x", "id": "deep"}, "thinkingLevel": "medium"});
        let catalog = pi(&models, &state).unwrap();
        assert_eq!(catalog[0].efforts.as_ref().unwrap().len(), 5);
        assert_eq!(catalog[0].default_effort.as_deref(), Some("medium"));
        assert!(catalog[1].efforts.is_none());
        let deep = &catalog[2];
        assert!(deep.is_default);
        assert_eq!(
            deep.efforts
                .as_ref()
                .unwrap()
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            ["minimal", "low", "medium", "high", "xhigh"]
        );
        assert_eq!(deep.default_effort.as_deref(), Some("medium"));
    }

    #[test]
    fn selection_falls_back_and_passes_only_what_the_model_supports() {
        let models = vec![
            Model {
                id: "a".into(),
                label: "A".into(),
                efforts: Some(vec![
                    Effort {
                        id: "low".into(),
                        label: "Low".into(),
                        is_default: false,
                    },
                    Effort {
                        id: "high".into(),
                        label: "High".into(),
                        is_default: true,
                    },
                ]),
                tiers: vec!["priority".into()],
                ..Model::default()
            },
            Model {
                id: "b".into(),
                label: "B".into(),
                is_default: true,
                ..Model::default()
            },
        ];
        // No choice: the catalog's default model, no effort it does not report.
        assert_eq!(
            resolve(&models, &Choice::default()),
            Settings {
                model: Some("b".into()),
                ..Settings::default()
            }
        );
        // A chosen model with an unsupported effort falls back to the model's default.
        let choice = Choice {
            model: Some("a".into()),
            effort: Some("max".into()),
            fast: true,
        };
        assert_eq!(
            resolve(&models, &choice),
            Settings {
                model: Some("a".into()),
                effort: Some("high".into()),
                tier: Some("priority".into())
            }
        );
        // A model the catalog no longer lists falls back; Fast without a tier is dropped.
        let gone = Choice {
            model: Some("gone".into()),
            effort: None,
            fast: true,
        };
        assert_eq!(resolve(&models, &gone).model.as_deref(), Some("b"));
        assert_eq!(resolve(&models, &gone).tier, None);
        let merged = merge(
            models,
            &[("custom-x".into(), Some(" X ".into()))],
            &["a".into()],
        );
        assert_eq!(
            merged.iter().map(|m| m.label.as_str()).collect::<Vec<_>>(),
            ["B", "X"]
        );
    }

    /// The profile's own choice of a provider stays, else the other profile's comes along.
    #[test]
    fn a_merge_brings_the_chosen_provider_along() {
        for (own, kept) in [(None, "claude"), (Some("pi"), "pi")] {
            let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            for (profile, selected) in [(&from, Some("claude")), (&to, own)] {
                let path = Preferences::path(profile.path());
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let file = json!({"version": 1, "selected": selected});
                std::fs::write(path, file.to_string()).unwrap();
            }
            Preferences::merge(from.path(), to.path()).unwrap();
            let merged = std::fs::read(Preferences::path(to.path())).unwrap();
            let merged: Value = serde_json::from_slice(&merged).unwrap();
            assert_eq!(merged["selected"], kept);
        }
    }

    #[test]
    fn preferences_round_trip_choices_and_favorites_across_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let mut prefs = Preferences::default();
        prefs.choices.insert(
            "codex".into(),
            Choice {
                model: Some("gpt-6.1-sol".into()),
                effort: Some("high".into()),
                fast: true,
            },
        );
        assert!(Preferences::toggle_favorite(
            &mut prefs.favorites,
            "codex",
            "gpt-6.1-sol"
        ));
        assert!(Preferences::is_favorite(
            &prefs.favorites,
            "codex",
            "gpt-6.1-sol"
        ));
        prefs.save(dir.path()).unwrap();

        let reloaded = Preferences::load(dir.path());
        assert_eq!(reloaded, prefs);
        assert!(Preferences::is_favorite(
            &reloaded.favorites,
            "codex",
            "gpt-6.1-sol"
        ));

        let mut updated = reloaded;
        assert!(!Preferences::toggle_favorite(
            &mut updated.favorites,
            "codex",
            "gpt-6.1-sol"
        ));
        assert!(!Preferences::is_favorite(
            &updated.favorites,
            "codex",
            "gpt-6.1-sol"
        ));
    }

    #[test]
    fn missing_preferences_start_writable_while_damaged_and_newer_stay_read_only() {
        let missing = tempfile::tempdir().unwrap();
        let loaded = Preferences::load(missing.path());
        assert!(loaded.writable());
        assert!(loaded.choices.is_empty() && loaded.favorites.is_empty());

        for (label, bytes) in [
            ("damaged", b"{broken".as_slice()),
            (
                "newer",
                br#"{"version":2,"choices":{},"favorites":{"codex":["future"]}}"#.as_slice(),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = Preferences::path(dir.path());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            let loaded = Preferences::load(dir.path());
            assert!(!loaded.writable(), "{label} preferences must be read-only");
            assert!(loaded.save(dir.path()).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }
}
