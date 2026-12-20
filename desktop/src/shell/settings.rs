//! A single settings writer for every window. The reader projects only the
//! preferences it implements, retaining the rest of the Electron object intact.
use super::catalog::{LANGUAGES, Strings, language};
use crate::store::fsio;
use evb_updater::{Channel, ReleaseTag};
use futures::channel::oneshot;
use gpui::{App, Global};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const VERSION: u64 = 2;
const MAX_SETTINGS: u64 = 4 << 20;
pub const LABELS: &[&str] = &[
    "settings.language",
    "settings.theme",
    "settings.uiScale",
    "settings.defaultZoom",
    "settings.defaultScrollMode",
    "settings.rememberDocumentView",
    // M23: the two separate opt-ins of section 12.1, both off by default.
    "settings.assistantPanel",
    "settings.agentMcp",
    // Opens the External MCP setup guide (M23); not a preference.
    "settings.agentMcpSetupGuide",
    "common.close",
];
const SCALES: &[(&str, &str, f32)] = &[
    ("auto", "settings.uiScaleAuto", 1.0),
    ("compact", "settings.uiScaleCompact", 0.9),
    ("default", "settings.uiScaleDefault", 1.0),
    ("comfortable", "settings.uiScaleComfortable", 1.1),
    ("large", "settings.uiScaleLarge", 1.25),
];
pub const ZOOMS: &[&str] = &["fit-width", "fit-height", "100", "125", "150"];

#[derive(Clone)]
pub struct Preferences {
    pub strings: Strings,
    pub dark: bool,
    pub continuous: bool,
    pub zoom: usize,
    /// `rememberDocumentView`: a normal open starts where the reader left the same bytes (M14).
    pub remember_view: bool,
    /// `assistantPanelEnabled`: the in-app assistant (M23).
    pub assistant: bool,
    /// `agentMcpEnabled`: the external MCP server (M23).
    pub agent_mcp: bool,
    scale: usize,
}

fn next(value: usize, delta: isize, len: usize) -> usize {
    (value as isize + delta).rem_euclid(len as isize) as usize
}

impl Preferences {
    fn from_json(data: &Value) -> Self {
        Self {
            strings: Strings::new(language(data["locale"].as_str().unwrap_or_default())),
            dark: data["theme"] == "dark",
            continuous: data["defaultContinuousScroll"].as_bool().unwrap_or(true),
            zoom: ZOOMS
                .iter()
                .position(|&id| data["defaultZoomPreset"] == id)
                .unwrap_or(0),
            remember_view: data["rememberDocumentView"] == true,
            assistant: data["assistantPanelEnabled"] == true,
            agent_mcp: data["agentMcpEnabled"] == true,
            scale: SCALES
                .iter()
                .position(|(id, _, _)| data["uiScale"] == *id)
                .unwrap_or(0),
        }
    }

    pub fn scale(&self) -> f32 {
        SCALES[self.scale].2
    }

    pub fn value(&self, row: usize) -> &str {
        let key = match row {
            0 => return LANGUAGES[self.strings.language].1,
            1 if self.dark => "settings.themeDark",
            1 => "settings.themeLight",
            2 => SCALES[self.scale].1,
            3 => match self.zoom {
                0 => "zoom.fitWidth",
                1 => "zoom.fitHeight",
                2 => return "100%",
                3 => return "125%",
                _ => return "150%",
            },
            4 if self.continuous => "settings.scrollContinuous",
            4 => "settings.scrollPageByPage",
            5 => return if self.remember_view { "✓" } else { "—" },
            6 => return if self.assistant { "✓" } else { "—" },
            7 => return if self.agent_mcp { "✓" } else { "—" },
            8 => return "›",
            _ => return "",
        };
        self.strings.text(key)
    }

    fn change(&mut self, row: usize, delta: isize) {
        match row {
            0 => self.strings = Strings::new(next(self.strings.language, delta, LANGUAGES.len())),
            1 => self.dark = !self.dark,
            2 => self.scale = next(self.scale, delta, SCALES.len()),
            3 => self.zoom = next(self.zoom, delta, ZOOMS.len()),
            4 => self.continuous = !self.continuous,
            5 => self.remember_view = !self.remember_view,
            6 => self.assistant = !self.assistant,
            7 => self.agent_mcp = !self.agent_mcp,
            _ => {}
        }
    }

    fn migrate(data: &mut Value) {
        // The v1 to v2 migration in contracts/settings.ts supplies these
        // two defaults. Leave a mixed client its other preferences intact.
        if data["version"].as_u64().unwrap_or(1) == 1 {
            if data["performanceMode"].is_null() {
                data["performanceMode"] = "auto".into();
            }
            if data["tabMemoryPolicy"].is_null() {
                data["tabMemoryPolicy"] = "conservative".into();
            }
        }
        data["version"] = VERSION.into();
    }

    fn patch(&self, data: &mut Value, row: usize) {
        Self::migrate(data);
        match row {
            0 => data["locale"] = LANGUAGES[self.strings.language].0.into(),
            1 => data["theme"] = if self.dark { "dark" } else { "light" }.into(),
            2 => data["uiScale"] = SCALES[self.scale].0.into(),
            3 => data["defaultZoomPreset"] = ZOOMS[self.zoom].into(),
            4 => data["defaultContinuousScroll"] = self.continuous.into(),
            5 => data["rememberDocumentView"] = self.remember_view.into(),
            6 => data["assistantPanelEnabled"] = self.assistant.into(),
            7 => data["agentMcpEnabled"] = self.agent_mcp.into(),
            _ => {}
        }
    }
}

#[derive(Clone)]
pub enum UpdateEdit {
    Channel(Channel),
    Skip(ReleaseTag),
}

impl UpdateEdit {
    fn apply(&self, data: &mut Value) {
        Preferences::migrate(data);
        match self {
            Self::Channel(channel) => {
                data["updateChannel"] = match channel {
                    Channel::Stable => "stable",
                    Channel::Nightly => "nightly",
                }
                .into();
                data.as_object_mut().unwrap().remove("skippedUpdateVersion");
            }
            Self::Skip(tag) => data["skippedUpdateVersion"] = tag.version().into(),
        }
    }
}

struct Proposed {
    edit: UpdateEdit,
    done: oneshot::Sender<bool>,
}

pub struct Settings {
    pub active: Preferences,
    pub error: Option<&'static str>,
    path: Option<PathBuf>,
    data: Value,
    saved: Option<Vec<u8>>,
    writable: bool,
    // A writer owns exactly one snapshot. Edits during its write are
    // coalesced into a single follow-up against the resulting bytes.
    pub saving: bool,
    pending: bool,
    proposed: Option<Proposed>,
}

impl Global for Settings {}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    use io::Read;
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !meta.is_file() || meta.len() > MAX_SETTINGS {
        return Err(io::Error::other("invalid settings file"));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_SETTINGS + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SETTINGS {
        return Err(io::Error::other("settings file grew"));
    }
    Ok(Some(bytes))
}

fn write(path: &Path, before: Option<&[u8]>, bytes: &[u8]) -> io::Result<()> {
    if read(path)?.as_deref() != before {
        return Err(io::Error::other("settings changed outside this session"));
    }
    fsio::write_atomic(path, bytes)
}

impl Settings {
    pub fn load(profile: Option<&Path>) -> Self {
        let path = profile.map(|dir| dir.join("settings.json"));
        let mut saved = None;
        let result = (|| {
            let Some(path) = &path else {
                return Ok(json!({}));
            };
            saved = read(path).map_err(|_| "errors.settings.storageUnavailable")?;
            let Some(bytes) = &saved else {
                return Ok(json!({}));
            };
            let data: Value = serde_json::from_slice(bytes).map_err(|_| "errors.settings.load")?;
            if !data.is_object() || (data.get("version").is_some() && !data["version"].is_u64()) {
                return Err("errors.settings.load");
            }
            if data["version"].as_u64().is_some_and(|v| v > VERSION) {
                return Err("errors.settings.newerVersion");
            }
            Ok(data)
        })();
        let error = result.as_ref().err().copied();
        let data = result.unwrap_or_else(|_| json!({}));
        Self {
            active: Preferences::from_json(&data),
            path,
            data,
            error,
            saved,
            writable: error.is_none(),
            saving: false,
            pending: false,
            proposed: None,
        }
    }

    pub fn channel(&self, build: Channel) -> Channel {
        match self.data["updateChannel"].as_str() {
            Some("nightly") => Channel::Nightly,
            Some("stable") => Channel::Stable,
            _ => build,
        }
    }

    pub fn skipped(&self, tag: &ReleaseTag) -> bool {
        self.data["skippedUpdateVersion"]
            .as_str()
            .is_some_and(|value| evb_updater::health::normalize_version(value) == tag.version())
    }

    pub fn cohort(&self) -> Option<&str> {
        self.data["nativeUpdateCohort"].as_str()
    }

    pub fn remember_cohort(cookie: &str, cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if !store.writable || store.path.is_none() || store.cohort() == Some(cookie) {
            return;
        }
        Preferences::migrate(&mut store.data);
        store.data["nativeUpdateCohort"] = cookie.into();
        store.pending = true;
        Self::flush(cx);
    }

    /// M23: sets `agentMcpEnabled`, as the row does; used when the user
    /// cancels a change or Codex registration fails.
    pub fn set_agent_mcp(enabled: bool, cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if store.active.agent_mcp == enabled {
            return;
        }
        store.active.agent_mcp = enabled;
        if store.writable && store.path.is_some() {
            store.active.patch(&mut store.data, 7);
            store.pending = true;
        }
        Self::flush(cx);
        cx.refresh_windows();
    }

    /// `suppressUnencryptedSaveNotice`: a Save of a protected PDF does not ask first (M18).
    pub fn suppresses_unencrypted_notice(&self) -> bool {
        self.data["suppressUnencryptedSaveNotice"] == true
    }

    /// The reader asked not to see the unencrypted-save notice again. A settings file that cannot be
    /// written keeps it on, as `unencryptedSaveNoticeGate` does.
    pub fn suppress_unencrypted_notice(cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if !store.writable || store.path.is_none() || store.suppresses_unencrypted_notice() {
            return;
        }
        Preferences::migrate(&mut store.data);
        store.data["suppressUnencryptedSaveNotice"] = true.into();
        store.pending = true;
        Self::flush(cx);
    }

    /// The stored object, for readers of fields this projection does not own.
    pub fn raw(&self) -> &Value {
        &self.data
    }

    /// M23: the UTC periods of an accepted usage count, as `persistPeriods` writes them.
    pub fn record_usage((day, week, month): (String, String, String), cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if !store.writable || store.path.is_none() {
            return;
        }
        Preferences::migrate(&mut store.data);
        store.data["usageCountLastSentDay"] = day.into();
        store.data["usageCountLastSentWeek"] = week.into();
        store.data["usageCountLastSentMonth"] = month.into();
        store.pending = true;
        Self::flush(cx);
    }

    pub fn settled(&self) -> bool {
        self.writable && !self.saving && !self.pending && self.proposed.is_none()
    }

    /// A new channel or skip is effective only after its snapshot commits.
    /// The writer still accepts and coalesces unrelated edits meanwhile.
    pub fn save_update(edit: UpdateEdit, cx: &mut App) -> Option<oneshot::Receiver<bool>> {
        let store = cx.global_mut::<Self>();
        if !store.writable || store.path.is_none() || store.proposed.is_some() {
            return None;
        }
        let (done, result) = oneshot::channel();
        store.proposed = Some(Proposed { edit, done });
        Self::flush(cx);
        Some(result)
    }

    pub fn change(row: usize, delta: isize, cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if !store.writable || row >= LABELS.len() - 1 {
            return;
        }
        store.active.change(row, delta);
        store.active.patch(&mut store.data, row);
        store.pending = true;
        Self::flush(cx);
        if row == 0 {
            super::menus(cx);
        }
        cx.refresh_windows();
    }

    pub fn flush(cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if store.saving || (!store.pending && store.proposed.is_none()) {
            return;
        }
        let Some(path) = store.path.clone() else {
            return;
        };
        let proposal = store.proposed.take();
        let mut snapshot = store.data.clone();
        if let Some(proposal) = &proposal {
            proposal.edit.apply(&mut snapshot);
        }
        let bytes = serde_json::to_vec_pretty(&snapshot).expect("settings object");
        let before = store.saved.clone();
        store.saving = true;
        let edited = std::mem::take(&mut store.pending);
        let task = cx
            .background_executor()
            .spawn(async move { write(&path, before.as_deref(), &bytes).map(|()| bytes) });
        cx.spawn(async move |cx| {
            let result = task.await;
            cx.update(|cx| {
                let store = cx.global_mut::<Self>();
                store.saving = false;
                match result {
                    Ok(bytes) => {
                        store.saved = Some(bytes);
                        store.error = None;
                        if let Some(proposal) = proposal {
                            proposal.edit.apply(&mut store.data);
                            let _ = proposal.done.send(true);
                        }
                        Self::flush(cx);
                    }
                    Err(_) => {
                        store.pending |= edited;
                        // A failed preference must not leak into a later
                        // unrelated write. Also release any queued waiter.
                        for proposal in proposal.into_iter().chain(store.proposed.take()) {
                            let _ = proposal.done.send(false);
                        }
                        store.error = Some("errors.settings.save");
                    }
                }
                cx.refresh_windows();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_switch_is_backward_readable_and_clears_only_the_skip() {
        let dir = crate::store::testing::scratch("update-channel");
        let file = dir.join("settings.json");
        let tag = ReleaseTag::parse_version("0.1.630-nightly.20261220.2").unwrap();
        let initial = Settings::load(Some(&dir));
        assert_eq!(initial.channel(Channel::Nightly), Channel::Nightly);
        let mut data = json!({"version":1, "locale":"pt-BR", "future":{"key":7},
            "nativeUpdateCohort":"1111-abcd-3456-7890"});
        UpdateEdit::Skip(tag.clone()).apply(&mut data);
        let bytes = serde_json::to_vec(&data).unwrap();
        write(&file, None, &bytes).unwrap();
        let before = Settings::load(Some(&dir));
        assert!(before.skipped(&tag));
        UpdateEdit::Channel(Channel::Stable).apply(&mut data);
        let next = serde_json::to_vec(&data).unwrap();
        write(&file, Some(&bytes), &next).unwrap();
        let after = Settings::load(Some(&dir));
        assert_eq!(after.channel(Channel::Nightly), Channel::Stable);
        assert!(!after.skipped(&tag));
        assert_eq!(after.data["future"]["key"], 7);
        assert_eq!(after.data["locale"], "pt-BR");
        assert_eq!(after.cohort(), before.cohort());
        assert_eq!(after.data["version"], VERSION);
        assert_eq!(after.data["tabMemoryPolicy"], "conservative");
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn channel_write_and_interleaved_edits_commit_in_order(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let mut done = cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            Settings::change(1, 1, cx);
            let done = Settings::save_update(UpdateEdit::Channel(Channel::Nightly), cx).unwrap();
            Settings::change(3, 1, cx);
            Settings::remember_cohort("1111-abcd-3456-7890", cx);
            let store = cx.global::<Settings>();
            assert_eq!(store.channel(Channel::Stable), Channel::Stable);
            assert!(!store.settled());
            done
        });
        cx.run_until_parked();
        assert_eq!(done.try_recv().unwrap(), Some(true));
        cx.read(|cx| {
            let store = cx.global::<Settings>();
            assert!(store.settled());
            assert_eq!(store.channel(Channel::Stable), Channel::Nightly);
            assert_eq!(store.data, Settings::load(Some(dir.path())).data);
            assert_eq!(store.data["theme"], "dark");
            assert_eq!(store.data["defaultZoomPreset"], "fit-height");
            assert_eq!(store.cohort(), Some("1111-abcd-3456-7890"));
        });
    }

    #[gpui::test]
    fn a_failed_channel_commit_cannot_leak_into_a_different_edit(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let before = br#"{"version":2,"updateChannel":"stable","skippedUpdateVersion":"0.1.631"}"#;
        fs::write(&file, before).unwrap();
        let mut done = cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            fs::write(&file, b"foreign write").unwrap();
            Settings::save_update(UpdateEdit::Channel(Channel::Nightly), cx).unwrap()
        });
        cx.run_until_parked();
        assert_eq!(done.try_recv().unwrap(), Some(false));
        assert_eq!(fs::read(&file).unwrap(), b"foreign write");
        fs::write(&file, before).unwrap();
        cx.update(|cx| Settings::change(1, 1, cx));
        cx.run_until_parked();
        let store = Settings::load(Some(dir.path()));
        assert_eq!(store.channel(Channel::Nightly), Channel::Stable);
        assert_eq!(store.data["skippedUpdateVersion"], "0.1.631");
        assert!(store.active.dark);
    }

    #[test]
    fn migrating_one_preference_retains_the_other_clients_data() {
        let mut data = json!({"version":1,"theme":"dark","performanceMode":"high",
            "updateChannel":"nightly","defaultZoomPreset":"125","authorName":"س"});
        let mut settings = Preferences::from_json(&data);
        assert_eq!(settings.value(3), "125%");
        settings.change(3, -1);
        settings.patch(&mut data, 3);
        assert_eq!(
            data,
            json!({"version":2,"theme":"dark","performanceMode":"high",
            "tabMemoryPolicy":"conservative","updateChannel":"nightly",
            "defaultZoomPreset":"100","authorName":"س"})
        );
    }

    #[test]
    fn changed_locale_preserves_foreign_keys_and_never_overwrites_a_newer_file() {
        let dir = crate::store::testing::scratch("shell-settings");
        let file = dir.join("settings.json");
        fs::write(
            &file,
            br#"{"version":2,"locale":"pt-BR","theme":"dark","x":{"n":9},"authorName":"A"}"#,
        )
        .unwrap();
        let mut store = Settings::load(Some(&dir));
        assert!(store.active.dark);
        assert_eq!(store.active.value(0), "Português (Brasil)");
        store.active.change(0, 1);
        store.active.patch(&mut store.data, 0);
        let bytes = serde_json::to_vec(&store.data).unwrap();
        write(&file, store.saved.as_deref(), &bytes).unwrap();
        let reloaded = Settings::load(Some(&dir));
        assert_eq!(reloaded.active.value(0), "Nederlands");
        assert_eq!(reloaded.data["x"]["n"], 9);
        assert_eq!(reloaded.data["authorName"], "A");
        for bad in [r#"{"version":99}"#, "[]", "broken"] {
            fs::write(&file, bad).unwrap();
            assert!(write(&file, Some(&bytes), &bytes).is_err());
            let rejected = Settings::load(Some(&dir));
            assert!(!rejected.writable);
            assert!(rejected.error.is_some());
            assert_eq!(fs::read_to_string(&file).unwrap(), bad);
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
