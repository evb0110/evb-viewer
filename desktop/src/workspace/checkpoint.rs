//! Crash checkpoints of windows (section 7.1), in the old app's format:
//! `document-store/workspaces/<window>.json` holds `{version: 1, tabs, layout}`
//! as `packages/document-store/workspaceCheckpoint.ts` writes it, with the
//! window's panes and views under `layout.checkpoint` as
//! `toStoredWorkspaceCheckpoint` stores them. A tab names its document
//! directory; whether it holds unsaved work is that directory's manifest's.
//!
//! The claim at startup follows `electron/workspaceCheckpointStore.ts`, for a
//! process that owns every window: all checkpoints belong to the session that
//! ended, so each comes back as a window, oldest first. Two native rules join it:
//! - A transfer writes the destination's copy of the tab, marked with its
//!   source, before the source drops it. A marked copy whose tab its source
//!   still holds is dropped: the move never committed. Otherwise it is the
//!   tab. Every window that takes a tab counts one more holder, so a file its
//!   window could not rewrite or delete loses the tab to the newer holder.
//!   Either way exactly one copy comes back.
//! - A tab whose working copy a start could not open shows its file from disk
//!   and names that directory as `lostDirectory`. Only that name brings the
//!   work back into the tab; the same path proves nothing.
//! - A claimed checkpoint is rewritten marked `restoring` until its documents
//!   opened. Found marked, the last start ended while it was restoring: its
//!   clean shown documents are not reopened (`closeRestoreDocuments`), so a
//!   document that stops the viewer cannot do it again on every start. With
//!   no such document in front, those that were opening behind it stay closed.
use super::layout::Node;

/// SHA-256 or immutable working revision and page choices.
pub type ScanCheckpoint = (String, String);
use crate::{
    bounded_json,
    layout::Anchor,
    scan::completed::Waiting,
    store::{
        Store,
        directory::DocumentDirectory,
        fsio,
        installed::{left_out, next},
        kept_notices::KeptOriginal,
        manifest::{self, DOCUMENTS_DIR, MANIFEST_NAME},
        meanwhile, reach, signed,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

pub const WORKSPACES_DIR: &str = "workspaces";
const RECOVERED_NAME: &str = "Recovered document.pdf";
const SUFFIX: &str = ".json";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabState {
    pub tab_id: String,
    pub pane_id: Option<String>,
    pub file_name: Option<String>,
    pub source_ref: Option<String>,
    /// Always `null` once stored: a working copy is found through `tabs[tabId].directory`.
    #[serde(default)]
    pub working_copy_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_to_tab_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_save_as_on_first_save: Option<bool>,
    #[serde(default)]
    pub is_djvu: bool,
    /// Whether the document opened as a decrypted copy, so a Save removes its protection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was_encrypted: Option<bool>,
    pub current_page: Option<u64>,
    pub zoom: Option<f64>,
    pub zoom_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuous_scroll: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right_to_left: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_margins: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_rotation: Option<u16>,
    /// Native: the semantic place inside the page, finer than `currentPage`.
    #[serde(
        default,
        deserialize_with = "bounded_json::usable",
        skip_serializing_if = "Option::is_none"
    )]
    pub anchor: Option<Anchor>,
    #[serde(
        default,
        deserialize_with = "bounded_json::usable",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) panels: Option<crate::viewport::Panels>,
    /// Native: Back and Forward, with the pages they belong to.
    #[serde(
        default,
        deserialize_with = "bounded_json::usable",
        skip_serializing_if = "Option::is_none"
    )]
    pub navigation: Option<super::navigation::History>,
    /// Native: the window this tab is moving from, until the move commits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer_from: Option<String>,
    /// Native: how many windows took this tab from another one. The highest count holds it now.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub holders: u64,
    /// Native: the directory of this tab's unsaved work, which the last start could not open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lost_directory: Option<String>,
    #[serde(
        default,
        deserialize_with = "bounded_json::usable",
        skip_serializing_if = "Option::is_none"
    )]
    pub scan_review: Option<ScanCheckpoint>,
    /// Native: what the Assistant and the reader said here, kept only over an update restart.
    #[serde(
        default,
        deserialize_with = "bounded_json::usable",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) chats: Option<Vec<crate::assistant::chat::Kept>>,
    /// Native: this tab was still opening in a checkpoint marked `restoring`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub opening: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub picture: bool,
    /// Native: this tab only waited for its password in a checkpoint marked `restoring`. It stopped nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asks_password: bool,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

impl TabState {
    pub fn blank(tab_id: String, pane_id: Option<String>) -> Self {
        Self {
            tab_id,
            pane_id,
            ..Self::default()
        }
    }

    pub fn has_document(&self) -> bool {
        self.source_ref.is_some()
            || (self.requires_save_as_on_first_save == Some(true) && self.file_name.is_some())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaneState {
    pub pane_id: String,
    pub tab_ids: Vec<String>,
    pub active_tab_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotReopened {
    pub file_name: Option<String>,
    pub source_ref: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    #[serde(
        default,
        deserialize_with = "crate::shell::placement::Placement::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub native_placement: Option<crate::shell::placement::Placement>,
    pub version: u8,
    pub captured_at: i64,
    pub active_pane_id: Option<String>,
    pub active_tab_id: Option<String>,
    pub layout: Option<Node>,
    /// Native: whether the window's sidebar is open. Before it belonged to the window, each tab kept
    /// its own answer in `panels`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_open: Option<bool>,
    /// Native: the same for the Assistant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_open: Option<bool>,
    pub panes: Vec<PaneState>,
    pub tabs: Vec<TabState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_reopened: Option<Vec<NotReopened>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restoring: bool,
}

impl Workspace {
    /// Whether the sidebar and the Assistant are open.
    pub fn sides(&self) -> (bool, bool) {
        let active = self
            .tabs
            .iter()
            .find(|tab| Some(&tab.tab_id) == self.active_tab_id.as_ref())
            .and_then(|tab| tab.panels);
        let kept = |side: fn(&crate::viewport::Panels) -> bool| active.as_ref().is_some_and(side);
        (
            self.sidebar_open
                .unwrap_or_else(|| kept(crate::viewport::Panels::sidebar_open)),
            self.assistant_open
                .unwrap_or_else(|| kept(crate::viewport::Panels::assistant_open)),
        )
    }

    fn single_pane(mut tabs: Vec<TabState>) -> Self {
        let pane = super::model::new_id("pane");
        for tab in &mut tabs {
            tab.pane_id = Some(pane.clone());
        }
        let active_tab_id = tabs.first().map(|tab| tab.tab_id.clone());
        Self {
            native_placement: None,
            version: 1,
            captured_at: 0,
            active_pane_id: Some(pane.clone()),
            active_tab_id: active_tab_id.clone(),
            layout: Some(Node::leaf(&pane)),
            sidebar_open: None,
            assistant_open: None,
            panes: vec![PaneState {
                pane_id: pane,
                tab_ids: tabs.iter().map(|tab| tab.tab_id.clone()).collect(),
                active_tab_id,
            }],
            tabs,
            not_reopened: None,
            restoring: false,
        }
    }

    fn places(&self, ids: &BTreeSet<String>) -> bool {
        let panes = match &self.layout {
            Some(layout) if layout.valid() => layout.panes(),
            None if self.panes.len() == 1 => vec![self.panes[0].pane_id.clone()],
            _ => return false,
        };
        let mut placed = BTreeSet::new();
        let mut listed = self.panes.iter().flat_map(|p| &p.tab_ids);
        panes.len() == self.panes.len()
            && panes.len() <= super::layout::MAX_PANES
            && panes
                .iter()
                .all(|id| self.panes.iter().any(|p| &p.pane_id == id))
            && listed.all(|id| ids.contains(id) && placed.insert(id))
            && placed.len() == ids.len()
    }
}

impl TabState {
    fn recover(
        mut value: Value,
        directories: &BTreeMap<String, String>,
        partial: &mut bool,
    ) -> Option<Self> {
        let tab = Self::deserialize(&value).ok().or_else(|| {
            *partial = true;
            // Only tabId is required. Let the tab schema judge each other field independently.
            value.as_object_mut()?.retain(|key, field| {
                key == "tabId" || Self::deserialize(json!({"tabId":"_", (key): &*field})).is_ok()
            });
            Self::deserialize(&value)
                .ok()
                .filter(|tab| directories.contains_key(&tab.tab_id) || tab.has_document())
        })?;
        *partial |= (!value["scanReview"].is_null() && tab.scan_review.is_none())
            || (!value["anchor"].is_null() && tab.anchor.is_none());
        (!tab.tab_id.trim().is_empty()
            && tab.holders < u64::MAX
            && tab
                .source_ref
                .as_ref()
                .is_none_or(|path| !path.trim().is_empty()))
        .then_some(tab)
    }
}

/// One window's checkpoint as stored: its view graph and each tab's document directory.
#[derive(Clone, Debug, PartialEq)]
pub struct Stored {
    /// Read-only evidence that a replacement cannot stand for the whole original.
    pub partial: bool,
    pub directories: BTreeMap<String, String>,
    pub workspace: Workspace,
}

impl Stored {
    pub fn has_document(&self) -> bool {
        !self.directories.is_empty() || self.workspace.tabs.iter().any(TabState::has_document)
    }

    /// The files its tabs show.
    pub fn sources(&self) -> Vec<PathBuf> {
        let tabs = self.workspace.tabs.iter();
        tabs.filter_map(|tab| tab.source_ref.as_deref())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .collect()
    }

    pub fn encode(&self) -> Vec<u8> {
        let tabs: serde_json::Map<String, Value> = self
            .directories
            .iter()
            .map(|(tab, directory)| (tab.clone(), json!({"directory": directory, "view": null})))
            .collect();
        serde_json::to_vec(&json!({"version": 1, "tabs": tabs,
            "layout": {"checkpoint": self.workspace}}))
        .expect("a checkpoint serializes")
    }

    /// Only a genuinely empty window is absent. A lost tab must leave evidence.
    #[cfg(test)]
    pub fn decode(bytes: &[u8]) -> Result<Option<Self>, String> {
        Ok(Some(Self::record(bytes)?).filter(Self::has_view))
    }

    fn has_view(&self) -> bool {
        self.partial
            || !self.workspace.tabs.is_empty()
            || self
                .workspace
                .not_reopened
                .as_ref()
                .is_some_and(|lost| !lost.is_empty())
    }

    /// Store inspection must distinguish a valid empty record from a broken one.
    pub(crate) fn record(bytes: &[u8]) -> Result<Self, String> {
        let mut value: Value = bounded_json::from_slice(bytes).map_err(|e| e.to_string())?;
        if value["version"] != 1 || !value["tabs"].is_object() {
            return Err("not a workspace checkpoint".into());
        }
        let mut directories = BTreeMap::new();
        let mut invalid = BTreeSet::new();
        for (tab, entry) in value["tabs"].as_object().unwrap() {
            if let Some(id) = entry["directory"]
                .as_str()
                .filter(|d| manifest::is_store_id(d))
            {
                directories.insert(tab.clone(), id.to_owned());
            } else {
                invalid.insert(tab.clone());
            }
        }
        // The Electron app names a document's directory before it first writes the window's view.
        // Nothing is damaged then, and the document is offered by its directory.
        if invalid.is_empty() && value.get("layout").is_some_and(Value::is_null) {
            return Ok(Self {
                partial: false,
                directories,
                workspace: Workspace::single_pane(Vec::new()),
            });
        }
        let graph = value
            .get_mut("layout")
            .and_then(|v| v.get_mut("checkpoint"))
            .filter(|v| v["version"] == 1)
            .ok_or("unreadable window")?;
        let raw = graph
            .get_mut("tabs")
            .and_then(Value::as_array_mut)
            .ok_or("missing tabs")?;
        let count = raw.len();
        let mut ids = BTreeSet::new();
        let mut partial = !invalid.is_empty();
        let tabs: Vec<_> = std::mem::take(raw)
            .into_iter()
            .filter_map(|v| TabState::recover(v, &directories, &mut partial))
            .filter(|tab| !invalid.contains(&tab.tab_id) && ids.insert(tab.tab_id.clone()))
            .collect();
        partial |= tabs.len() != count || directories.keys().any(|id| !ids.contains(id));
        if let Some(entries) = graph.get_mut("notReopened").and_then(Value::as_array_mut) {
            entries.retain(|entry| {
                let valid = NotReopened::deserialize(entry).is_ok();
                partial |= !valid;
                valid
            });
        }
        let workspace = match Workspace::deserialize(&*graph) {
            Ok(w)
                if count == 0
                    && invalid.is_empty()
                    && w.panes.iter().all(|p| p.tab_ids.is_empty()) =>
            {
                w
            }
            _ if tabs.is_empty() => return Err("no readable tabs".into()),
            Ok(mut w) if w.places(&ids) => {
                w.tabs = tabs;
                w
            }
            _ => {
                partial = true;
                Workspace {
                    captured_at: graph["capturedAt"].as_i64().unwrap_or_default(),
                    restoring: graph["restoring"].as_bool().unwrap_or_default(),
                    not_reopened: Option::deserialize(&graph["notReopened"]).ok().flatten(),
                    native_placement: crate::shell::placement::Placement::decode(
                        &graph["nativePlacement"],
                    ),
                    ..Workspace::single_pane(tabs)
                }
            }
        };
        partial |= !graph["nativePlacement"].is_null() && workspace.native_placement.is_none();
        Ok(Self {
            partial,
            directories,
            workspace,
        })
    }
}

/// One checkpoint file read back: `Err` when it cannot be read, `Ok(None)` when it holds neither a view nor a directory.
pub type Found = (String, Result<Option<Stored>, String>);

/// Every window's checkpoint in a store. A crashed write's temporary file is no checkpoint.
pub fn read_all(root: &Path) -> io::Result<Vec<Found>> {
    read_records(root, |_, _| {})
}

fn read_records(root: &Path, mut damaged: impl FnMut(&str, &[u8])) -> io::Result<Vec<Found>> {
    let dir = root.join(WORKSPACES_DIR);
    let mut found = Vec::new();
    for name in fsio::list(&dir)? {
        let Some(window) = name
            .strip_suffix(SUFFIX)
            .filter(|id| manifest::is_store_id(id))
        else {
            continue;
        };
        let read = fs::read(dir.join(&name))
            .map_err(|error| error.to_string())
            .and_then(|bytes| {
                let record = Stored::record(&bytes)?;
                if record.partial {
                    damaged(window, &bytes);
                }
                Ok(Some(record).filter(|s| s.has_view() || !s.directories.is_empty()))
            });
        found.push((window.to_owned(), read));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

/// A store root's `workspaces/` folder.
#[derive(Clone)]
pub struct Checkpoints {
    pub(crate) store: Store,
}

/// Whether a document directory holds work its destination lacks (`holdsUnsavedWork`). A manifest that
/// exists but cannot be read counts: it is kept for a later start. Without a manifest there is nothing to
/// give back yet, and `DocumentDirectory::remove_leftover` keeps what may still be work.
pub fn holds_unsaved_work(root: &Path, directory: &str) -> bool {
    let dir = root.join(DOCUMENTS_DIR).join(directory);
    match meanwhile::read_manifest(&dir) {
        // An open's own decrypted or repaired copy the reader did not edit is not restored (M18).
        Ok(manifest) => {
            // The copy of a takeover that was under way can be the only one.
            let copied = manifest
                .taken_file()
                .is_some_and(|file| dir.join(file).try_exists().unwrap_or(true));
            copied || manifest.is_dirty() && !manifest.is_unedited_prepared_open()
        }
        Err(error) => !fsio::is_missing(&error),
    }
}

/// A checkpoint can use a different spelling of the same destination's folder.
/// The manifest already holds the store's resolved spelling.
fn same_destination(source: Option<&str>, destination: Option<&str>) -> bool {
    match (source, destination) {
        (Some(source), Some(destination)) => {
            // The folder of a file can only be resolved on a drive that answers.
            source == destination || {
                let (source, destination) = (PathBuf::from(source), PathBuf::from(destination));
                let resolved = {
                    let source = source.clone();
                    move || fsio::resolve_destination(&source).ok()
                };
                reach::work(&[source], resolved).flatten() == Some(destination)
            }
        }
        (None, None) => true,
        _ => false,
    }
}

impl Checkpoints {
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    fn path(&self, window: &str) -> io::Result<PathBuf> {
        if !manifest::is_store_id(window) {
            return Err(fsio::invalid(format!("invalid window id: {window}")));
        }
        Ok(self
            .store
            .root()
            .join(WORKSPACES_DIR)
            .join(format!("{window}{SUFFIX}")))
    }

    pub fn write(&self, window: &str, stored: &Stored) -> io::Result<()> {
        // Chats are for this user alone. Every other checkpoint keeps the rights it always had.
        let chats = stored.workspace.tabs.iter().any(|tab| tab.chats.is_some());
        let write = if chats {
            fsio::write_private
        } else {
            fsio::write_atomic
        };
        write(&self.path(window)?, &stored.encode())
            .map_err(|error| fsio::name_full_disk(self.store.root(), error))
    }

    /// The user closed this window.
    pub fn remove(&self, window: &str) -> io::Result<()> {
        let path = self.path(window)?;
        next::let_go(
            self.store.root(),
            WORKSPACES_DIR,
            &format!("{window}{SUFFIX}"),
        );
        Self::delete(&path)
    }

    /// The windows `heirs`, whose checkpoints are on disk, hold the tabs of this one now.
    pub fn hand_over(&self, window: &str, heirs: &[String]) -> io::Result<()> {
        let path = self.path(window)?;
        let heirs: Vec<_> = heirs.iter().map(|id| format!("{id}{SUFFIX}")).collect();
        next::hand_over(self.store.root(), &format!("{window}{SUFFIX}"), &heirs);
        Self::delete(&path)
    }

    /// Removes a checkpoint that a start could not use, without saying what became of its window.
    pub fn discard(&self, window: &str) -> io::Result<()> {
        Self::delete(&self.path(window)?)
    }

    fn delete(path: &Path) -> io::Result<()> {
        crate::store::drill::point("workspace-remove")?;
        fsio::remove(path)
    }

    pub fn read_all(&self) -> io::Result<Vec<Found>> {
        read_all(self.store.root())
    }

    #[cfg(test)]
    pub(crate) fn plan_claim(&self) -> io::Result<Claim> {
        self.plan_claim_with(&Waiting::default())
    }

    pub(super) fn plan_claim_with(&self, waiting: &Waiting) -> io::Result<Claim> {
        let root = self.store.root();
        let mut failed = Vec::new();
        let mut found = read_records(root, |owner, bytes| {
            if left_out::keep_window(root, owner, bytes).is_err() {
                failed.push(owner.to_owned());
            }
        })?;
        let uncopied = self.keep_waiting(&mut found, waiting);
        let (discarded, mut kept_originals) = self.settle_discarded(waiting);
        // A checkpoint may predate a Save As or the move of an open file.
        // Its explicitly named directory, not its stored suggestion, owns that decision.
        for (_, stored) in &mut found {
            let Ok(Some(stored)) = stored else { continue };
            for tab in &mut stored.workspace.tabs {
                let Some(id) = stored.directories.get(&tab.tab_id) else {
                    continue;
                };
                if waiting.adoptions.contains(id) {
                    *tab = TabState::blank(tab.tab_id.clone(), tab.pane_id.clone());
                    stored.directories.remove(&tab.tab_id);
                    continue;
                }
                if uncopied.contains(id)
                    || waiting.copies.contains(id)
                    || self.store.stays_closed(id)
                {
                    continue;
                }
                let path = root.join(DOCUMENTS_DIR).join(id).join(MANIFEST_NAME);
                let Ok(bytes) = fs::read(path) else { continue };
                let Ok(manifest) = manifest::decode_bytes(&bytes) else {
                    continue;
                };
                // A draft write or the last Undo can win the race with the window checkpoint.
                if manifest.destination.is_none()
                    && !manifest.is_dirty()
                    && let Some(original) = manifest.picture()
                {
                    tab.file_name = original
                        .path
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned());
                    tab.picture = true;
                    tab.source_ref = Some(original.path.to_string_lossy().into_owned());
                    tab.requires_save_as_on_first_save = None;
                    continue;
                }
                if (manifest.destination.is_none() && manifest.current.is_none())
                    || (tab.requires_save_as_on_first_save != Some(true)
                        && manifest.destination.is_some()
                        && same_destination(
                            tab.source_ref.as_deref(),
                            manifest.destination.as_deref(),
                        ))
                {
                    continue;
                }
                let protected = root
                    .join("signed-originals")
                    .join(format!("{id}.json"))
                    .exists();
                if tab.source_ref != manifest.destination || manifest.destination.is_none() {
                    tab.file_name = Some(recovered_name(&manifest, tab.file_name.as_deref()));
                }
                tab.requires_save_as_on_first_save =
                    (manifest.destination.is_none() || protected).then_some(true);
                tab.picture = false;
                tab.source_ref = manifest.destination;
            }
            // The tab shows its file. The record of discarded work waits for its Save alone.
            stored.directories.retain(|_, id| !discarded.contains(id));
        }
        for id in &discarded {
            let kept = {
                let id = id.clone();
                self.store.on_drive(&id.clone(), move |store| {
                    let document = DocumentDirectory::open(store, &id).ok()?;
                    document.remove().ok()
                })
            };
            kept_originals.extend(kept.unwrap_or_default());
        }
        let unsaved = |dir: &str| uncopied.contains(dir) || waiting.unsaved(root, dir);
        let mut claim = plan(found, &unsaved, |shown| {
            let (recovered, kept) = self.unshown_settled(shown, waiting);
            kept_originals.extend(kept);
            recovered
        });
        claim.taken.retain(|owner| !failed.contains(owner));
        claim.unreadable.extend(failed);
        claim.kept_originals = kept_originals;
        claim.uncopied = uncopied;
        Ok(claim)
    }

    /// The documents whose work the reader discarded while a Save was under way. Settles that Save where it
    /// can: the file the tab names is then the one the Save left.
    fn settle_discarded(&self, waiting: &Waiting) -> (BTreeSet<String>, Vec<KeptOriginal>) {
        let mut kept_originals = Vec::new();
        let dir = self.store.root().join(DOCUMENTS_DIR);
        let mut discarded = BTreeSet::new();
        for id in fsio::list(&dir).unwrap_or_default() {
            if !manifest::is_store_id(&id)
                || waiting.copies.contains(&id)
                || !meanwhile::read_manifest(&dir.join(&id)).is_ok_and(|m| m.is_discarded())
            {
                continue;
            }
            let kept = {
                let id = id.clone();
                self.store.on_drive(&id.clone(), move |store| {
                    let mut document = DocumentDirectory::open(store, &id).ok()?;
                    Some(document.take_kept_originals())
                })
            };
            kept_originals.extend(kept.unwrap_or_default());
            discarded.insert(id);
        }
        (discarded, kept_originals)
    }

    /// Gives each tab with a result that waits for its copy the document that holds it: one of the store,
    /// or else one of the old file, under a new id that the store has nothing under. Returns those ids.
    /// The tab keeps the file and its Save As state, so the next checkpoint names the result again.
    fn keep_waiting(&self, found: &mut [Found], waiting: &Waiting) -> BTreeSet<String> {
        let root = self.store.root();
        let mut holders = waiting.results.clone();
        let mut uncopied = BTreeSet::new();
        for (_, stored) in found {
            let Ok(Some(stored)) = stored else { continue };
            let workspace = &mut stored.workspace;
            let mut left_out = workspace.not_reopened.take().unwrap_or_default();
            left_out.retain(|entry| {
                let Some(path) = waiting.result(entry.source_ref.as_deref()) else {
                    return true;
                };
                // A document of the store comes back in a tab of its own.
                if holders[&path].is_none()
                    && let Some(pane) = workspace.panes.first_mut()
                {
                    let tab = super::model::new_id("tab");
                    pane.tab_ids.push(tab.clone());
                    pane.active_tab_id.get_or_insert(tab.clone());
                    workspace.tabs.push(TabState {
                        file_name: entry.file_name.clone(),
                        source_ref: entry.source_ref.clone(),
                        ..TabState::blank(tab, Some(pane.pane_id.clone()))
                    });
                    return false;
                }
                holders[&path].is_none()
            });
            workspace.not_reopened = Some(left_out).filter(|entries| !entries.is_empty());
            for tab in &mut workspace.tabs {
                let own = stored.directories.get(&tab.tab_id);
                // Its own copy goes on, also when the old file is gone.
                if own.is_some_and(|id| waiting.copies.contains(id)) {
                    tab.requires_save_as_on_first_save = Some(true);
                    continue;
                }
                let Some(path) = waiting.result(tab.source_ref.as_deref()) else {
                    continue;
                };
                if let Some(id) = own.filter(|id| !waiting.broken.contains(*id))
                    && manifest::is_in(&root.join(DOCUMENTS_DIR).join(id)).unwrap_or(true)
                {
                    continue;
                }
                let holder = holders.get_mut(&path).unwrap().get_or_insert_with(|| {
                    let id = super::model::new_id("scan-cleanup");
                    uncopied.insert(id.clone());
                    id
                });
                tab.requires_save_as_on_first_save = Some(true);
                stored
                    .directories
                    .insert(tab.tab_id.clone(), holder.clone());
            }
        }
        uncopied
    }

    #[cfg(test)]
    pub fn remove_leftovers(&self) {
        self.remove_leftovers_but(&Waiting::default(), &mut []);
    }

    /// The document directories a crash left behind that hold nothing to restore: private copies whose
    /// edits were saved or undone, and M18's own decrypted or repaired copies nobody edited, which must
    /// not outlive their session. They go before a start restores anything, while no view holds a
    /// document. A directory without a manifest goes only when it holds no work, every checkpoint was read
    /// and none names it. Nothing that waits for a place of its own goes.
    pub fn remove_leftovers_but(&self, waiting: &Waiting, windows: &mut [Stored]) {
        let root = self.store.root();
        let found = self.read_all().ok();
        // Keep a Save As receipt until every checkpoint has actually replaced the old
        // destination. A second crash before those writes must still find the real destination.
        let mut sources_by_directory = BTreeMap::<String, Vec<(Option<String>, bool)>>::new();
        for (_, stored) in found.iter().flatten() {
            let Ok(Some(stored)) = stored else { continue };
            for tab in &stored.workspace.tabs {
                if tab.has_document()
                    && let Some(id) = stored.directories.get(&tab.tab_id)
                {
                    sources_by_directory.entry(id.clone()).or_default().push((
                        tab.source_ref.clone(),
                        tab.requires_save_as_on_first_save == Some(true),
                    ));
                }
            }
        }
        let named = found.and_then(|found| {
            let mut named = BTreeSet::new();
            for (_, stored) in found {
                if let Some(stored) = stored.ok()? {
                    named.extend(stored.directories.into_values());
                }
            }
            Some(named)
        });
        let mut retired = BTreeSet::new();
        for id in fsio::list(&root.join(DOCUMENTS_DIR)).unwrap_or_default() {
            if !manifest::is_store_id(&id)
                || self.store.leaves_alone(&id)
                || waiting.adoptions.contains(&id)
                || waiting.unsaved(root, &id)
            {
                continue;
            }
            let path = root.join(DOCUMENTS_DIR).join(&id).join(MANIFEST_NAME);
            if let Some(sources) = sources_by_directory.get(&id)
                && let Ok(bytes) = fs::read(&path)
                && let Ok(manifest) = manifest::decode_bytes(&bytes)
                && sources.iter().any(|(source, first_save)| {
                    if manifest.destination.is_some() {
                        !same_destination(source.as_deref(), manifest.destination.as_deref())
                    } else {
                        *first_save
                    }
                })
            {
                continue;
            }
            if (path.exists() || named.as_ref().is_some_and(|named| !named.contains(&id)))
                && let Ok(true) = DocumentDirectory::remove_leftover(&self.store, &id)
            {
                retired.insert(id);
            }
        }
        // A retired clean copy leaves plain source tabs. Reporting it as lost work
        // would prevent RestoreLinks from attaching sleeping views to their owner.
        // Picture views still use that identity to share a single conversion.
        for window in windows {
            for tab in &window.workspace.tabs {
                if !tab.picture
                    && window
                        .directories
                        .get(&tab.tab_id)
                        .is_some_and(|id| retired.contains(id))
                {
                    window.directories.remove(&tab.tab_id);
                }
            }
        }
    }

    /// Document directories with unsaved work that no surviving tab shows, offered as recovered tabs
    /// (`findUnshownUnsavedDirectories`). Only PDFs, as the old app offers them.
    #[cfg(test)]
    pub fn unshown(&self, named: &BTreeSet<String>) -> Vec<Recovered> {
        self.unshown_settled(named, &Waiting::default()).0
    }

    fn unshown_settled(
        &self,
        named: &BTreeSet<String>,
        waiting: &Waiting,
    ) -> (Vec<Recovered>, Vec<KeptOriginal>) {
        let mut found = Vec::new();
        let mut kept_originals = Vec::new();
        let dir = self.store.root().join(DOCUMENTS_DIR);
        for id in fsio::list(&dir).unwrap_or_default() {
            if !manifest::is_store_id(&id) || named.contains(&id) || waiting.adoptions.contains(&id)
            {
                continue;
            }
            // A manifest that exists but cannot be read is offered too: its recovery fails, which the
            // start reports, and the directory stays for a later start (#1609).
            let manifest = match meanwhile::read_manifest(&dir.join(&id)) {
                Ok(manifest) => manifest,
                Err(error) if fsio::is_missing(&error) => continue,
                Err(_) => {
                    found.push(Recovered {
                        directory: id,
                        file_name: RECOVERED_NAME.to_owned(),
                        source_ref: None,
                        requires_save_as: true,
                    });
                    continue;
                }
            };
            let waits = waiting.copies.contains(&id);
            // M18: an open's own copy nobody edited is not offered; `remove_leftovers_but` takes it.
            // A clean directory with an unsettled publish still enters the settle path below, then
            // cleans up without offering a tab.
            if !waits
                && (manifest.is_discarded()
                    || (manifest.is_settled()
                        && (!manifest.is_dirty() || manifest.is_unedited_prepared_open())))
            {
                continue;
            }
            // Settle an unshown publish receipt (for example an unadopted Save As whose tab was
            // closed cleanly, or an owed kept-version receipt on a saved document) before offering
            // recovery: if nothing unsaved remains, clean up the directory without reopening a tab.
            let manifest = if !manifest.is_settled() {
                let settled = {
                    let id = id.clone();
                    self.store.on_drive(&id.clone(), move |store| {
                        let mut document = DocumentDirectory::open(store, &id).ok()?;
                        let kept = document.take_kept_originals();
                        let state = document.state();
                        if !waits && !state.damaged && !state.dirty {
                            if document.snapshot().is_settled() {
                                let _ = document.clean_up();
                            }
                            return Some((kept, None));
                        }
                        // A combined draft still awaits its pages. The on-disk manifest names the previous one.
                        let mut settled = document.snapshot().clone();
                        settled.drafts = document.draft_files().next().map(str::to_owned);
                        Some((kept, Some(settled)))
                    })
                };
                match settled {
                    Some((kept, manifest)) => {
                        kept_originals.extend(kept);
                        match manifest {
                            Some(manifest) => manifest,
                            None => continue,
                        }
                    }
                    None => manifest,
                }
            } else {
                manifest
            };
            if !waits && (!manifest.is_dirty() || manifest.is_unedited_prepared_open())
                || manifest.ext != "pdf"
            {
                continue;
            }
            let root = self.store.root();
            let record = root.join(signed::DIR).join(format!("{id}.json"));
            let protected = record.exists()
                && !signed::read(root, &id)
                    .is_some_and(|record| manifest.has_ended_protection(&record));
            found.push(Recovered {
                file_name: recovered_name(&manifest, None),
                requires_save_as: manifest.destination.is_none() || protected || waits,
                source_ref: manifest.destination,
                directory: id,
            });
        }
        (found, kept_originals)
    }
}

/// A filename offered in Save As, never a destination inferred from a store name. `shown`: the name on
/// the document's tab, the only place where the old app keeps the name of a document it made.
pub(super) fn recovered_name(manifest: &manifest::Manifest, shown: Option<&str>) -> String {
    manifest
        .destination
        .as_deref()
        .and_then(|d| Path::new(d).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .or_else(|| {
            [manifest.name.as_deref(), shown]
                .into_iter()
                .flatten()
                .find(|name| {
                    !name.contains(['/', '\\', ':'])
                        && Path::new(name).file_name() == Some(std::ffi::OsStr::new(name))
                })
                .map(str::to_owned)
        })
        .unwrap_or_else(|| RECOVERED_NAME.to_owned())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Recovered {
    pub directory: String,
    pub file_name: String,
    pub source_ref: Option<String>,
    pub requires_save_as: bool,
}

/// What a claim brings back.
#[derive(Debug, Default, PartialEq)]
pub struct Claim {
    /// One per window, oldest first: the last one is in front.
    pub windows: Vec<Stored>,
    /// Checkpoints the claim consumed; removed once the new ones are written.
    pub taken: Vec<String>,
    /// For each of those that held a window, the places in `windows` of the ones its tabs are in now.
    pub heirs: BTreeMap<String, Vec<usize>>,
    /// Checkpoints kept as they are because they cannot be read.
    pub unreadable: Vec<String>,
    /// Kept-original copies produced while settling pending publish receipts for unshown directories.
    pub kept_originals: Vec<KeptOriginal>,
    /// Documents of a scan cleanup result that the store has no copy of yet: their tabs name the file.
    pub uncopied: BTreeSet<String>,
}

impl Claim {
    /// Tabs that show a document, the count the updater's session inspection reports.
    pub fn documents(&self) -> usize {
        self.windows
            .iter()
            .flat_map(|window| &window.workspace.tabs)
            .filter(|tab| tab.has_document())
            .count()
    }

    /// Everything can come back and every pane has the Start page in front, so a painted
    /// Start page shows a working start. A document in front has to paint its own page.
    pub fn starts_without_a_visible_document(&self) -> bool {
        self.unreadable.is_empty()
            && self.windows.iter().all(|stored| {
                let workspace = &stored.workspace;
                let shows_document = |id: &String| {
                    stored.directories.contains_key(id)
                        || workspace
                            .tabs
                            .iter()
                            .any(|tab| tab.tab_id == *id && tab.has_document())
                };
                workspace.not_reopened.as_ref().is_none_or(Vec::is_empty)
                    && !workspace
                        .panes
                        .iter()
                        .filter_map(|pane| pane.active_tab_id.as_ref())
                        .any(shows_document)
            })
    }
}

/// Plans the windows to restore. `unsaved` tells whether a directory holds unsaved work.
fn plan(
    found: Vec<Found>,
    unsaved: &dyn Fn(&str) -> bool,
    unshown: impl FnOnce(&BTreeSet<String>) -> Vec<Recovered>,
) -> Claim {
    let mut claim = Claim::default();
    let mut windows = Vec::new();
    let mut held = BTreeMap::new();
    for (owner, read) in found {
        match read {
            Ok(Some(stored)) => {
                let tabs: BTreeSet<_> = stored
                    .workspace
                    .tabs
                    .iter()
                    .map(|tab| tab.tab_id.clone())
                    .collect();
                let directories: BTreeSet<_> = if stored.has_view() {
                    BTreeSet::new()
                } else {
                    stored.directories.values().cloned().collect()
                };
                held.insert(owner.clone(), (tabs, directories));
                windows.push(stored);
                claim.taken.push(owner);
            }
            Ok(None) => claim.taken.push(owner),
            Err(_) => claim.unreadable.push(owner),
        }
    }
    windows.sort_by_key(|stored| stored.workspace.captured_at);
    // The newest holder of each tab, among the windows that hold it without a pending move.
    let mut newest = BTreeMap::<String, u64>::new();
    let mut with_document = BTreeMap::<String, u64>::new();
    for tab in windows.iter().flat_map(|stored| &stored.workspace.tabs) {
        if tab.transfer_from.is_some() {
            continue;
        }
        for (holders, counts) in [
            (&mut newest, true),
            (&mut with_document, tab.has_document()),
        ] {
            if counts {
                let count = holders.entry(tab.tab_id.clone()).or_default();
                *count = tab.holders.max(*count);
            }
        }
    }
    // While the window a tab moves from still holds it, the move did not happen. Without that window the
    // tab is the destination's, and any older holder is a file that stayed behind.
    let stays = |tab: &TabState| {
        with_document
            .get(&tab.tab_id)
            .is_some_and(|holders| holders + 1 >= tab.holders)
    };
    for tab in windows.iter().flat_map(|stored| &stored.workspace.tabs) {
        if tab.transfer_from.is_some() && !stays(tab) {
            let count = newest.entry(tab.tab_id.clone()).or_default();
            *count = tab.holders.max(*count);
        }
    }
    let mut seen = BTreeSet::new();
    for stored in &mut windows {
        let restoring = std::mem::take(&mut stored.workspace.restoring);
        let shown: BTreeSet<String> = stored
            .workspace
            .panes
            .iter()
            .filter_map(|pane| pane.active_tab_id.clone())
            .collect();
        let mut dropped = BTreeSet::new();
        let mut not_reopened = stored.workspace.not_reopened.take().unwrap_or_default();
        let directories = &stored.directories;
        let tabs = std::mem::take(&mut stored.workspace.tabs);
        let clean = |tab: &TabState| {
            tab.has_document() && !directories.get(&tab.tab_id).is_some_and(|d| unsaved(d))
        };
        // The one in front first. Without one, a file behind it stopped the start: it must not stop each.
        let front = tabs
            .iter()
            .any(|tab| shown.contains(&tab.tab_id) && clean(tab) && !tab.asks_password);
        for mut tab in tabs {
            let opening = std::mem::take(&mut tab.opening) && !front;
            let asked = std::mem::take(&mut tab.asks_password);
            let directory = directories.get(&tab.tab_id);
            let returns = tab.transfer_from.take().is_some() && stays(&tab);
            if returns || newest[&tab.tab_id] > tab.holders {
                dropped.insert(tab.tab_id.clone());
                continue;
            }
            if !seen.insert(tab.tab_id.clone()) {
                dropped.insert(tab.tab_id.clone());
                continue;
            }
            if tab.has_document() && tab.source_ref.is_none() && directory.is_none() {
                // The orphan, if still on disk, is offered separately by its directory.
                tab = TabState::blank(tab.tab_id, tab.pane_id);
            }
            if restoring && clean(&tab) && !asked && (opening || shown.contains(&tab.tab_id)) {
                let entry = NotReopened {
                    file_name: tab.file_name.clone(),
                    source_ref: tab.source_ref.clone(),
                };
                if !not_reopened.contains(&entry) {
                    not_reopened.push(entry);
                }
                tab = TabState::blank(tab.tab_id, tab.pane_id);
            }
            stored.workspace.tabs.push(tab);
        }
        if !not_reopened.is_empty() {
            stored.workspace.not_reopened = Some(not_reopened);
        }
        for pane in &mut stored.workspace.panes {
            pane.tab_ids.retain(|tab| !dropped.contains(tab));
            if pane
                .active_tab_id
                .as_ref()
                .is_some_and(|tab| dropped.contains(tab))
            {
                pane.active_tab_id = pane.tab_ids.first().cloned();
            }
        }
        let kept: BTreeSet<&String> = stored.workspace.tabs.iter().map(|t| &t.tab_id).collect();
        stored.directories.retain(|tab, _| kept.contains(tab));
    }
    // A window the claim emptied entirely (its only tab moved away) does not come back.
    windows.retain(|stored| !stored.workspace.tabs.is_empty());
    // Electron can name a dirty directory before its tab enters the layout.
    // Count only tabs we will actually open, after resolving transfers.
    let shown = windows
        .iter()
        .flat_map(|stored| stored.directories.values().cloned())
        .collect();
    let mut unshown = unshown(&shown);
    // Work a tab lost comes back in the tab that names its directory (one, or the linked views of one
    // document). Anything else is offered in a tab of its own: a tab that shows the same file may have
    // been opened from disk on purpose.
    unshown.retain(|recovered| {
        let mut owned = false;
        for stored in &mut windows {
            for tab in &mut stored.workspace.tabs {
                if tab.lost_directory.as_ref() != Some(&recovered.directory)
                    || stored.directories.contains_key(&tab.tab_id)
                {
                    continue;
                }
                if recovered.source_ref.is_some() {
                    tab.source_ref = recovered.source_ref.clone();
                }
                tab.file_name = Some(recovered.file_name.clone());
                if recovered.requires_save_as {
                    tab.requires_save_as_on_first_save = Some(true);
                }
                stored
                    .directories
                    .insert(tab.tab_id.clone(), recovered.directory.clone());
                owned = true;
            }
        }
        !owned
    });
    if !unshown.is_empty() {
        if windows.is_empty() {
            windows.push(Stored {
                partial: false,
                directories: BTreeMap::new(),
                workspace: Workspace::single_pane(Vec::new()),
            });
        }
        let target = windows.last_mut().unwrap();
        let pane = target
            .workspace
            .active_pane_id
            .clone()
            .filter(|id| target.workspace.panes.iter().any(|p| p.pane_id == *id))
            .or_else(|| target.workspace.panes.first().map(|p| p.pane_id.clone()));
        for recovered in unshown {
            let tab_id = super::model::new_id("tab");
            target
                .directories
                .insert(tab_id.clone(), recovered.directory.clone());
            if let Some(found) = target
                .workspace
                .panes
                .iter_mut()
                .find(|p| Some(&p.pane_id) == pane.as_ref())
            {
                found.tab_ids.push(tab_id.clone());
                found.active_tab_id.get_or_insert(tab_id.clone());
            }
            target.workspace.tabs.push(TabState {
                file_name: Some(recovered.file_name),
                source_ref: recovered.source_ref,
                requires_save_as_on_first_save: recovered.requires_save_as.then_some(true),
                ..TabState::blank(tab_id, pane.clone())
            });
        }
    }
    // A viewless record hands over by directory, not by its never-displayed tab ids.
    claim.heirs = held
        .into_iter()
        .filter_map(|(owner, (held, directories))| {
            if directories.iter().any(|id| {
                !windows
                    .iter()
                    .any(|stored| stored.directories.values().any(|found| found == id))
                    && unsaved(id)
            }) {
                claim.taken.retain(|taken| taken != &owner);
                claim.unreadable.push(owner);
                return None;
            }
            let has_one = |stored: &Stored| {
                stored
                    .workspace
                    .tabs
                    .iter()
                    .any(|tab| held.contains(&tab.tab_id))
                    || stored
                        .directories
                        .values()
                        .any(|id| directories.contains(id))
            };
            let places = windows.iter().enumerate();
            let heirs = places.filter(|(_, stored)| has_one(stored));
            Some((owner, heirs.map(|(place, _)| place).collect()))
        })
        .collect();
    claim.windows = windows;
    claim
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(captured_at: i64, tabs: &[(&str, Option<&str>, Option<&str>)]) -> Stored {
        let pane = format!("pane-{captured_at}");
        Stored {
            partial: false,
            directories: tabs
                .iter()
                .filter_map(|(tab, dir, _)| Some((tab.to_string(), (*dir)?.to_string())))
                .collect(),
            workspace: Workspace {
                sidebar_open: None,
                assistant_open: None,
                native_placement: None,
                version: 1,
                captured_at,
                active_pane_id: Some(pane.clone()),
                active_tab_id: tabs.first().map(|t| t.0.to_string()),
                layout: Some(Node::leaf(&pane)),
                panes: vec![PaneState {
                    pane_id: pane.clone(),
                    tab_ids: tabs.iter().map(|t| t.0.to_string()).collect(),
                    active_tab_id: tabs.first().map(|t| t.0.to_string()),
                }],
                tabs: tabs
                    .iter()
                    .map(|(tab, _, from)| TabState {
                        source_ref: Some(format!("/books/{tab}.pdf")),
                        file_name: Some(format!("{tab}.pdf")),
                        current_page: Some(3),
                        transfer_from: from.map(str::to_owned),
                        ..TabState::blank(tab.to_string(), Some(pane.clone()))
                    })
                    .collect(),
                not_reopened: None,
                restoring: false,
            },
        }
    }

    #[test]
    fn viewed_picture_missing_after_undo_restores_the_source_not_an_empty_draft() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        let picture = root.path().join("scan.png");
        let output = root.path().join("engine.pdf");
        fs::write(&picture, b"original").unwrap();
        fs::write(&output, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let edits =
            crate::pilot_edit::PilotEdit::viewed_picture(&store, &picture, &output).unwrap();
        let id = edits.directory_id().unwrap();
        let mut stale = window(1, &[("scan", Some(&id), None)]);
        stale.workspace.tabs[0].source_ref = None;
        stale.workspace.tabs[0].requires_save_as_on_first_save = Some(true);
        let checkpoints = Checkpoints::new(store);
        checkpoints.write("window", &stale).unwrap();
        drop(edits);
        fs::remove_file(&picture).unwrap();
        let plan = checkpoints.plan_claim().unwrap();
        let tab = &plan.windows[0].workspace.tabs[0];
        assert_eq!(tab.source_ref.as_deref(), picture.to_str());
        assert_eq!(tab.file_name.as_deref(), Some("scan.png"));
        assert_ne!(tab.requires_save_as_on_first_save, Some(true));
        assert!(crate::application::grant::Grant::acquire(picture).is_err());
    }

    #[test]
    fn only_a_document_in_front_has_to_paint_after_an_update() {
        let mut stored = window(5, &[("start", None, None), ("book", Some("doc-1"), None)]);
        stored.workspace.tabs[0] = TabState::blank("start".into(), None);
        let claim = |stored: &Stored| Claim {
            windows: vec![stored.clone()],
            ..Claim::default()
        };
        assert!(claim(&stored).starts_without_a_visible_document());
        let unreadable = Claim {
            unreadable: vec!["window-x.json".into()],
            ..claim(&stored)
        };
        assert!(!unreadable.starts_without_a_visible_document());

        let mut in_front = stored.clone();
        in_front.workspace.panes[0].active_tab_id = Some("book".into());
        assert!(!claim(&in_front).starts_without_a_visible_document());

        stored.workspace.not_reopened = Some(vec![NotReopened {
            file_name: Some("lost.pdf".into()),
            source_ref: None,
        }]);
        assert!(!claim(&stored).starts_without_a_visible_document());
    }

    #[test]
    fn damaged_session_keeps_ten_tabs_and_defaults_only_the_bad_view() {
        let names: Vec<_> = (0..10).map(|i| format!("tab-{i}")).collect();
        let tabs: Vec<_> = names.iter().map(|id| (id.as_str(), None, None)).collect();
        let mut value: Value = serde_json::from_slice(&window(5, &tabs).encode()).unwrap();
        let tab = &mut value["layout"]["checkpoint"]["tabs"][4];
        tab["zoom"] = json!("bad");
        tab["viewMode"] = json!(false);
        tab["scanReview"] = json!(["digest", "choices"]);
        let saved = Stored::decode(&serde_json::to_vec(&value).unwrap())
            .unwrap()
            .unwrap();
        assert!(saved.partial);
        assert_eq!(
            saved.workspace.tabs[4].scan_review,
            Some(("digest".into(), "choices".into()))
        );
        assert_eq!(saved.workspace.tabs.len(), 10);
        for (i, tab) in saved.workspace.tabs.iter().enumerate() {
            assert_eq!(tab.source_ref, Some(format!("/books/tab-{i}.pdf")));
            assert_eq!(tab.current_page, Some(3));
        }
    }

    #[test]
    fn damaged_session_recovers_a_broken_layout_but_distinguishes_empty_from_unreadable() {
        let mut value: Value =
            serde_json::from_slice(&window(1, &[("a", None, None), ("b", None, None)]).encode())
                .unwrap();
        let decode = |v: &Value| Stored::decode(&serde_json::to_vec(v).unwrap());
        value["layout"]["checkpoint"]["notReopened"] = json!([{"fileName":"later.pdf"}]);
        value["layout"]["checkpoint"]["layout"] = json!("broken");
        let saved = decode(&value).unwrap().unwrap();
        assert!(saved.partial);
        assert_eq!(
            saved.workspace.not_reopened.unwrap()[0]
                .file_name
                .as_deref(),
            Some("later.pdf")
        );
        assert_eq!(saved.workspace.panes.len(), 1);
        assert_eq!(saved.workspace.panes[0].tab_ids, ["a", "b"]);
        value["layout"]["checkpoint"]["tabs"] = json!([false, null]);
        assert!(decode(&value).is_err());
        assert_eq!(Stored::decode(&window(1, &[]).encode()), Ok(None));
        value["layout"]["checkpoint"]["tabs"] = json!([]);
        assert!(decode(&value).is_err(), "pane still names missing tabs");
    }

    #[test]
    fn a_window_that_never_wrote_its_view_is_not_damaged() {
        let mut value = json!({"version":1, "tabs":{"a":{"directory":"draft"}}, "layout":null});
        let decode = |v: &Value| Stored::decode(&serde_json::to_vec(v).unwrap());
        assert_eq!(decode(&value), Ok(None));
        value["tabs"]["b"] = json!({"directory":"../elsewhere"});
        assert!(decode(&value).is_err());
    }

    #[test]
    fn damaged_save_as_flag_keeps_the_generated_tabs_review() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        let output = root.path().join("output.pdf");
        fs::write(&output, crate::whiteboard::build_blank_pdf(3)).unwrap();
        let edits = crate::pilot_edit::PilotEdit::generated_in(
            &store,
            root.path().join("Combined.pdf"),
            &output,
        )
        .unwrap();
        let id = edits.directory_id().unwrap();
        let mut stored = window(1, &[("combined", Some(&id), None)]);
        let tab = &mut stored.workspace.tabs[0];
        tab.source_ref = None;
        tab.file_name = Some("Combined.pdf".into());
        tab.scan_review = Some(("lease".into(), "choices".into()));
        let mut value: Value = serde_json::from_slice(&stored.encode()).unwrap();
        value["layout"]["checkpoint"]["tabs"][0]["requiresSaveAsOnFirstSave"] = json!("bad");
        drop(edits);
        let checkpoints = Checkpoints::new(store);
        let path = checkpoints.path("owner").unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value.to_string()).unwrap();
        let claim = checkpoints.plan_claim().unwrap();
        assert_eq!(claim.documents(), 1);
        let tab = &claim.windows[0].workspace.tabs[0];
        assert_eq!(tab.tab_id, "combined");
        assert_eq!(tab.requires_save_as_on_first_save, Some(true));
        assert_eq!(tab.current_page, Some(3));
        assert_eq!(tab.scan_review, stored.workspace.tabs[0].scan_review);
    }

    #[test]
    fn repeated_interrupted_starts_keep_one_copy_and_one_notice() {
        let root = tempfile::tempdir().unwrap();
        let checkpoints = Checkpoints::new(Store::open(root.path()).unwrap());
        let mut value: Value =
            serde_json::from_slice(&window(1, &[("a", None, None)]).encode()).unwrap();
        let path = checkpoints.path("owner").unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let strings = crate::shell::catalog::Strings::new(0);
        for (zoom, copies, notices) in [("bad", 1, 1), ("bad", 1, 0), ("changed", 2, 1)] {
            value["layout"]["checkpoint"]["tabs"][0]["zoom"] = json!(zoom);
            fs::write(&path, value.to_string()).unwrap();
            // A crash before handover leaves the original checkpoint in place.
            assert_eq!(checkpoints.plan_claim().unwrap().taken, ["owner"]);
            let untold = left_out::untold(root.path());
            assert_eq!(untold.notices(root.path(), &strings).len(), notices);
            untold.told(root.path()).unwrap();
            assert_eq!(
                fsio::list(&left_out::dir(root.path()))
                    .unwrap()
                    .iter()
                    .filter(|name| name.starts_with("owner."))
                    .count(),
                copies
            );
        }
    }

    #[test]
    fn a_failed_evidence_flush_keeps_the_original_window() {
        use crate::store::drill::testing;
        let root = tempfile::tempdir().unwrap();
        let checkpoints = Checkpoints::new(Store::open(root.path()).unwrap());
        let stored = window(1, &[("good", None, None)]);
        let mut value: Value = serde_json::from_slice(&stored.encode()).unwrap();
        value["tabs"]["missing"] = json!({"directory":"draft"});
        let path = checkpoints.path("owner").unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let bytes = serde_json::to_vec(&value).unwrap();
        fs::write(&path, &bytes).unwrap();
        testing::on("full-sync", || {
            Err(io::Error::other("failed evidence flush"))
        });
        let claim = checkpoints.plan_claim();
        testing::clear();
        let claim = claim.unwrap();
        assert_eq!(claim.documents(), 1);
        assert!(claim.taken.is_empty());
        assert_eq!(claim.unreadable, ["owner"]);
        assert_eq!(fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn damaged_session_offers_an_omitted_tabs_unsaved_work_once() {
        let root = crate::store::testing::scratch("damaged-tab");
        let checkpoints = Checkpoints::new(Store::open(&root).unwrap());
        let stored = window(1, &[("good", None, None), ("bad", Some("draft"), None)]);
        let mut value: Value = serde_json::from_slice(&stored.encode()).unwrap();
        value["layout"]["checkpoint"]["tabs"][1]["tabId"] = json!(42);
        let path = checkpoints.path("owner").unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let bytes = serde_json::to_vec(&value).unwrap();
        fs::write(&path, &bytes).unwrap();
        let dir = root.join(DOCUMENTS_DIR).join("draft");
        fs::create_dir_all(&dir).unwrap();
        let mut manifest = manifest::Manifest::new("pdf".into(), None);
        manifest.destination = Some(root.join("work.pdf").to_string_lossy().into());
        manifest.drafts = Some("drafts-1.json".into());
        fs::write(dir.join(MANIFEST_NAME), manifest::encode_bytes(&manifest)).unwrap();
        let claim = checkpoints.plan_claim().unwrap();
        assert!(claim.unreadable.is_empty());
        assert_eq!(claim.documents(), 2);
        assert_eq!(claim.windows[0].workspace.tabs[0].tab_id, "good");
        assert_eq!(
            claim.windows[0]
                .directories
                .values()
                .filter(|id| *id == "draft")
                .count(),
            1
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
        checkpoints.write("replacement", &claim.windows[0]).unwrap();

        checkpoints
            .hand_over("owner", &["replacement".into()])
            .unwrap();
        let saved = fs::read_dir(root.join("left-out"))
            .unwrap()
            .filter_map(Result::ok)
            .find(|e| e.path().extension().is_some_and(|ext| ext == "json"))
            .unwrap();
        assert_eq!(fs::read(saved.path()).unwrap(), bytes);
        let notice = left_out::untold(&root);
        let strings = crate::shell::catalog::Strings::new(0);
        assert!(notice.notices(&root, &strings)[0].contains(saved.path().to_str().unwrap()));
        notice.told(&root).unwrap();
        assert!(left_out::untold(&root).is_empty());
        assert_eq!(checkpoints.plan_claim().unwrap().documents(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn placement_is_optional_and_damage_does_not_discard_tabs() {
        let old = window(5, &[("tab-a", Some("doc-1"), None)]);
        let mut value: Value = serde_json::from_slice(&old.encode()).unwrap();
        assert!(
            value["layout"]["checkpoint"]
                .get("nativePlacement")
                .is_none()
        );
        let valid = json!({"display":"screen","mode":"maximized",
            "bounds":{"origin":{"x":-800,"y":44},"size":{"width":780,"height":600}}});
        value["layout"]["checkpoint"]["nativePlacement"] = valid.clone();
        let decode = |v: &Value| {
            Stored::decode(&serde_json::to_vec(v).unwrap())
                .unwrap()
                .unwrap()
        };
        let stored = decode(&value);
        assert!(stored.workspace.native_placement.is_some());
        assert_eq!(Stored::decode(&stored.encode()).unwrap().unwrap(), stored);
        let mut absurd = valid;
        absurd["bounds"]["origin"]["x"] = json!(1e80);
        for broken in [Value::Null, json!("bad"), json!({"mode":"unknown"}), absurd] {
            let partial = !broken.is_null();
            value["layout"]["checkpoint"]["nativePlacement"] = broken;
            assert_eq!(
                decode(&value),
                Stored {
                    partial,
                    ..old.clone()
                }
            );
        }
    }

    #[test]
    fn an_odd_place_or_half_a_character_does_not_cost_the_window() {
        let old = window(5, &[("tab-a", Some("doc-1"), None)]);
        let mut value: Value = serde_json::from_slice(&old.encode()).unwrap();
        // A place that is not a number is written as null.
        for odd in [
            Value::Null,
            json!("text"),
            json!({"page": 1, "pageYFraction": null}),
        ] {
            value["layout"]["checkpoint"]["tabs"][0]["anchor"] = odd.clone();
            let stored = Stored::decode(&serde_json::to_vec(&value).unwrap()).unwrap();
            assert_eq!(
                stored.unwrap(),
                Stored {
                    partial: !odd.is_null(),
                    ..old.clone()
                },
                "{odd}"
            );
        }
        value["layout"]["checkpoint"]["tabs"][0]["fileName"] = json!("half HALF.pdf");
        let text = value.to_string().replace("HALF", r"\ud83d");
        let stored = Stored::decode(text.as_bytes()).ok().flatten();
        let name = stored.and_then(|stored| stored.workspace.tabs[0].file_name.clone());
        assert_eq!(name.as_deref(), Some("half \u{fffd}.pdf"));
    }

    #[test]
    fn the_format_round_trips_and_matches_the_old_app_envelope() {
        let stored = window(5, &[("tab-a", Some("doc-1"), None)]);
        let bytes = stored.encode();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value["tabs"]["tab-a"],
            json!({"directory":"doc-1","view":null})
        );
        let tab = &value["layout"]["checkpoint"]["tabs"][0];
        assert_eq!(tab["workingCopyRef"], Value::Null);
        assert_eq!(tab["zoomMode"], Value::Null);
        assert_eq!(tab["isDjvu"], false);
        assert!(tab.get("isDirty").is_none());
        assert_eq!(Stored::decode(&bytes).unwrap().unwrap(), stored);
        assert!(
            Stored::decode(b"{\"version\":1,\"tabs\":{\"t\":{\"directory\":\"../x\"}}}").is_err()
        );
        assert_eq!(
            Stored::decode(br#"{"version":1,"tabs":{},"layout":null}"#),
            Ok(None)
        );
    }

    #[test]
    fn a_tab_moving_between_windows_comes_back_exactly_once_whatever_the_crash_point() {
        // Crash after the destination wrote its copy, before the source dropped the tab.
        let source = window(1, &[("tab-m", Some("doc-m"), None), ("tab-s", None, None)]);
        let destination = window(2, &[("tab-m", Some("doc-m"), Some("w-source"))]);
        let claim = plan(
            vec![
                ("w-source".into(), Ok(Some(source.clone()))),
                ("w-dest".into(), Ok(Some(destination.clone()))),
            ],
            &|_| true,
            |_| Vec::new(),
        );
        let tabs: Vec<&str> = claim
            .windows
            .iter()
            .flat_map(|w| w.workspace.tabs.iter().map(|t| t.tab_id.as_str()))
            .collect();
        assert_eq!(tabs, ["tab-m", "tab-s"]);
        assert_eq!(
            claim.windows.len(),
            1,
            "the destination held only the uncommitted copy"
        );
        assert_eq!(claim.taken, ["w-source", "w-dest"]);
        assert_eq!(claim.heirs["w-source"], [0]);
        assert_eq!(claim.heirs["w-dest"], [0]);
        // Crash after the source dropped it, before the destination cleared the mark.
        let committed = window(1, &[("tab-s", None, None)]);
        let claim = plan(
            vec![
                ("w-source".into(), Ok(Some(committed))),
                ("w-dest".into(), Ok(Some(destination))),
            ],
            &|_| true,
            |_| Vec::new(),
        );
        let moved = &claim.windows[1].workspace.tabs[0];
        assert_eq!(moved.tab_id, "tab-m");
        assert_eq!(moved.transfer_from, None);
        assert_eq!(claim.windows[1].directories["tab-m"], "doc-m");
        assert_eq!(claim.documents(), 2);
    }

    #[test]
    fn a_start_that_ended_while_restoring_keeps_unsaved_tabs_and_skips_clean_shown_ones() {
        let mut stored = window(1, &[("tab-clean", None, None)]);
        stored.workspace.restoring = true;
        let mut dirty = window(2, &[("tab-dirty", Some("doc-d"), None)]);
        dirty.workspace.restoring = true;
        let claim = plan(
            vec![
                ("w1".into(), Ok(Some(stored))),
                ("w2".into(), Ok(Some(dirty))),
                ("w3".into(), Err("unreadable".into())),
            ],
            &|dir| dir == "doc-d",
            |_| {
                vec![Recovered {
                    directory: "doc-orphan".into(),
                    file_name: "Recovered document.pdf".into(),
                    source_ref: None,
                    requires_save_as: true,
                }]
            },
        );
        let clean = &claim.windows[0].workspace;
        assert!(!clean.tabs[0].has_document());
        assert_eq!(
            clean.not_reopened.as_deref().unwrap()[0]
                .file_name
                .as_deref(),
            Some("tab-clean.pdf")
        );
        assert!(!clean.restoring);
        let last = &claim.windows[1];
        assert!(last.workspace.tabs[0].has_document());
        assert_eq!(last.workspace.tabs.len(), 2);
        assert_eq!(
            last.workspace.tabs[1].requires_save_as_on_first_save,
            Some(true)
        );
        assert_eq!(last.workspace.panes[0].tab_ids.len(), 2);
        assert_eq!(claim.unreadable, ["w3"]);
    }

    #[test]
    fn a_tab_left_at_its_password_question_lets_the_documents_in_front_come_back() {
        let stored = window(1, &[("tab-front", None, None), ("tab-locked", None, None)]);
        let claim = plan(
            vec![("w1".into(), Ok(Some(stored)))],
            &|_| false,
            |_| vec![],
        );
        let workspace = &claim.windows[0].workspace;
        assert!(workspace.tabs.iter().all(TabState::has_document));
        assert_eq!(workspace.not_reopened, None);
    }

    /// E023/E136: a start that lost a tab's working copy opened its file as last saved and wrote a
    /// checkpoint that names the directory as lost. The start that finds it again restores it there only.
    #[test]
    fn a_lost_working_copy_found_again_comes_back_in_its_own_tab() {
        let mut stored = window(
            1,
            &[("tab-lost", None, None), ("tab-other", Some("doc-o"), None)],
        );
        stored.workspace.tabs[0].lost_directory = Some("doc-l".into());
        // A linked view of the same document.
        let mut view = stored.workspace.tabs[0].clone();
        view.tab_id = "tab-view".into();
        view.linked_to_tab_id = Some("tab-lost".into());
        stored.workspace.tabs.push(view);
        stored.workspace.panes[0].tab_ids.push("tab-view".into());
        let claim = plan(vec![("w1".into(), Ok(Some(stored)))], &|_| true, |shown| {
            assert!(!shown.contains("doc-l"));
            vec![
                Recovered {
                    directory: "doc-l".into(),
                    file_name: "tab-lost.pdf".into(),
                    source_ref: Some("/books/tab-lost.pdf".into()),
                    requires_save_as: false,
                },
                Recovered {
                    directory: "doc-new".into(),
                    file_name: "new.pdf".into(),
                    source_ref: Some("/books/new.pdf".into()),
                    requires_save_as: false,
                },
            ]
        });
        let window = &claim.windows[0];
        assert_eq!(window.directories["tab-lost"], "doc-l");
        assert_eq!(window.directories["tab-view"], "doc-l");
        assert_eq!(window.directories["tab-other"], "doc-o");
        let tabs: Vec<_> = window
            .workspace
            .tabs
            .iter()
            .map(|t| t.source_ref.clone())
            .collect();
        assert_eq!(tabs.len(), 4, "{tabs:?}");
        assert_eq!(tabs[3].as_deref(), Some("/books/new.pdf"));
        assert_eq!(window.workspace.panes[0].tab_ids.len(), 4);
    }

    /// A08.01: a tab that shows the same file from disk is no evidence that it owns the orphaned edits.
    #[test]
    fn an_orphan_never_takes_over_a_tab_that_only_shows_the_same_file() {
        for hint in [None, Some("doc-other")] {
            let mut stored = window(1, &[("tab-disk", None, None)]);
            stored.workspace.tabs[0].lost_directory = hint.map(str::to_owned);
            let claim = plan(vec![("w1".into(), Ok(Some(stored)))], &|_| true, |_| {
                vec![Recovered {
                    directory: "doc-orphan".into(),
                    file_name: "tab-disk.pdf".into(),
                    source_ref: Some("/books/tab-disk.pdf".into()),
                    requires_save_as: false,
                }]
            });
            let window = &claim.windows[0];
            assert!(!window.directories.contains_key("tab-disk"));
            assert_eq!(window.workspace.tabs.len(), 2, "the edits are offered too");
            assert_eq!(
                window.directories[&window.workspace.tabs[1].tab_id],
                "doc-orphan"
            );
        }
    }

    /// A08.02: a source whose file could not be rewritten or deleted still names the moved tab.
    #[test]
    fn the_window_that_took_a_tab_last_keeps_it_whatever_files_stay_behind() {
        let held = |at, window_tabs: &[(&str, Option<&str>, Option<&str>)], holders| {
            let mut stored = window(at, window_tabs);
            stored.workspace.tabs[0].holders = holders;
            stored
        };
        let first = held(
            1,
            &[("tab-m", Some("doc-m"), None), ("tab-s", None, None)],
            0,
        );
        let second = held(2, &[("tab-m", Some("doc-m"), None)], 1);
        let third = held(3, &[("tab-m", Some("doc-m"), Some("w2"))], 2);
        let place = |files: &[&Stored]| {
            let found = files
                .iter()
                .enumerate()
                .map(|(i, stored)| (format!("w{i}"), Ok(Some((*stored).clone()))))
                .collect();
            let claim = plan(found, &|_| true, |shown| {
                assert!(shown.contains("doc-m"));
                Vec::new()
            });
            let places: Vec<_> = claim
                .windows
                .iter()
                .filter(|w| w.workspace.tabs.iter().any(|tab| tab.tab_id == "tab-m"))
                .map(|w| w.workspace.captured_at)
                .collect();
            assert_eq!(places.len(), 1, "exactly one copy");
            places[0]
        };
        assert_eq!(place(&[&first, &second]), 2, "the move committed");
        assert_eq!(place(&[&first, &second, &third]), 2, "the next one did not");
        assert_eq!(place(&[&first, &third]), 3, "the next one did");
    }

    #[test]
    fn an_edited_directory_named_before_its_tab_is_visible_is_recovered_once() {
        let root = crate::store::testing::scratch("workspace-unshown");
        let checkpoints = Checkpoints::new(Store::open(&root).unwrap());
        let mut stored = window(1, &[("tab-a", Some("shown"), None)]);
        // writeOwnerCheckpoint names edited documents that have not made
        // it into the layout yet by directory id, not by a visible tab id.
        stored
            .directories
            .insert("new-doc".into(), "new-doc".into());
        checkpoints.write("w-1", &stored).unwrap();
        for id in ["shown", "new-doc"] {
            let dir = root.join(DOCUMENTS_DIR).join(id);
            fs::create_dir_all(&dir).unwrap();
            let mut manifest = manifest::Manifest::new("pdf".into(), None);
            manifest.destination = Some(root.join(format!("{id}.pdf")).to_string_lossy().into());
            manifest.drafts = Some("drafts-1.json".into());
            fs::write(dir.join(MANIFEST_NAME), manifest::encode_bytes(&manifest)).unwrap();
        }
        let claim = checkpoints.plan_claim().unwrap();
        assert_eq!(claim.documents(), 2);
        let window = &claim.windows[0];
        assert_eq!(window.directories.len(), 2);
        assert_eq!(window.directories["tab-a"], "shown");
        assert_eq!(
            window.directories[&window.workspace.tabs[1].tab_id],
            "new-doc"
        );
        fs::remove_dir_all(root).unwrap();
    }

    /// M18: a crash restores every unsaved document, M21's unsaved generated output and a recovered
    /// document's drafts included, and an open's own decrypted or repaired copy once the reader edits
    /// it. Only that copy unedited stays behind, and its last view removes it.
    #[test]
    fn a_crash_restores_unsaved_work_but_not_an_unedited_prepared_open() {
        use crate::store::directory::{
            Change, DocumentDirectory, DraftGuard, Init, Mutation, Name, Source,
        };
        use crate::store::manifest::PreparedOpen;
        let root = crate::store::testing::scratch("workspace-prepared");
        let store = Store::open(&root).unwrap();
        let checkpoints = Checkpoints::new(store.clone());
        let source = root.join("book.pdf");
        fs::write(&source, b"%PDF-1.7 source").unwrap();
        let make = |open_only: bool, marked: bool, drafted: bool| {
            let mut doc = DocumentDirectory::create(
                &store,
                Name::File("book.pdf"),
                None,
                if marked {
                    Init::Prepared(&source, PreparedOpen::Decrypted)
                } else {
                    Init::Destination(&source)
                },
            )
            .unwrap();
            doc.mutate(
                None,
                Mutation::new(Change::Rewrite {
                    source: Source::Bytes(b"%PDF-1.7 working copy"),
                    imported: false,
                    open_only,
                    destination: None,
                }),
            )
            .unwrap();
            if drafted {
                let expected = doc.state().current.map(|current| current.id);
                doc.set_drafts(expected, Some(json!({"version": 1})), DraftGuard::default())
                    .unwrap();
            }
            doc
        };
        let prepared = make(true, true, false);
        let edited = make(true, true, true);
        let generated = make(false, false, false);
        let recovered = make(true, false, true);
        let ids = [&prepared, &edited, &generated, &recovered].map(|doc| doc.id().to_owned());
        let mut stored = window(
            1,
            &[
                ("tab-p", Some(&ids[0]), None),
                ("tab-e", Some(&ids[1]), None),
                ("tab-g", Some(&ids[2]), None),
                ("tab-r", Some(&ids[3]), None),
            ],
        );
        // These views show the file that the directories were opened from.
        let source = fsio::resolve_destination(&source).unwrap();
        for tab in &mut stored.workspace.tabs {
            tab.source_ref = Some(source.to_string_lossy().into_owned());
        }
        checkpoints.write("w-1", &stored).unwrap();
        // The crash: nothing retires the directories, and the next start reads the checkpoint. Its
        // claim recovers the directories that hold unsaved work (`session::claim`); the tab of the
        // unedited copy opens its source again, which asks for the password again.
        drop((prepared, edited, generated, recovered));
        assert!(!holds_unsaved_work(&root, &ids[0]));
        for id in &ids[1..] {
            assert!(holds_unsaved_work(&root, id), "{id} is unsaved work");
        }
        assert_eq!(checkpoints.plan_claim().unwrap().windows.len(), 1);
        // Unnamed by any checkpoint, the same directories: only unsaved work is offered.
        let offered: BTreeSet<String> = checkpoints
            .unshown(&BTreeSet::new())
            .into_iter()
            .map(|recovered| recovered.directory)
            .collect();
        assert_eq!(offered, ids[1..].iter().cloned().collect());
        checkpoints.remove_leftovers();
        let left: BTreeSet<String> = fsio::list(&root.join(DOCUMENTS_DIR))
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(left, ids[1..].iter().cloned().collect());
        fs::remove_dir_all(root).unwrap();
    }

    /// A crash after a Save or an undo leaves a private copy with nothing unsaved, one during the copy
    /// can leave a directory without a manifest. The next start removes the first, and the second when it
    /// is empty. It keeps everything it cannot judge.
    #[test]
    fn a_start_removes_leftover_private_copies_and_keeps_unsaved_work() {
        use crate::store::directory::{DocumentDirectory, DraftGuard, Init, Name};
        let root = crate::store::testing::scratch("workspace-leftovers");
        let store = Store::open(&root).unwrap();
        let checkpoints = Checkpoints::new(store.clone());
        let source = root.join("book.pdf");
        fs::write(&source, b"%PDF-1.7 source").unwrap();
        let make = |drafted: bool| {
            let mut doc = DocumentDirectory::create(
                &store,
                Name::File("book.pdf"),
                None,
                Init::Destination(&source),
            )
            .unwrap();
            if drafted {
                doc.set_drafts(None, Some(json!({"version": 1})), DraftGuard::default())
                    .unwrap();
            }
            doc.id().to_owned()
        };
        let clean = make(false);
        let edited = make(true);
        let documents = root.join(DOCUMENTS_DIR);
        for id in ["cut-short", "named", "unreadable"] {
            fs::create_dir_all(documents.join(id)).unwrap();
            fs::write(documents.join(id).join("r1.pdf"), b"%PDF-1.7 part").unwrap();
        }
        fs::create_dir(documents.join("empty")).unwrap();
        fs::write(documents.join("unreadable").join(MANIFEST_NAME), b"{").unwrap();
        let mut stored = window(
            1,
            &[
                ("tab-c", Some(&clean), None),
                ("tab-e", Some(&edited), None),
                ("tab-n", Some("named"), None),
            ],
        );
        // Only the first two directories were created from this file.
        let resolved = fsio::resolve_destination(&source).unwrap();
        for tab in &mut stored.workspace.tabs[..2] {
            tab.source_ref = Some(resolved.to_string_lossy().into_owned());
        }
        checkpoints.write("w-1", &stored).unwrap();
        let left = || {
            fsio::list(&documents)
                .unwrap()
                .into_iter()
                .collect::<BTreeSet<_>>()
        };
        let kept = |ids: &[&str]| {
            ids.iter()
                .map(|id| (*id).to_owned())
                .collect::<BTreeSet<_>>()
        };
        // An unreadable checkpoint may name the directory without a manifest.
        let torn = root.join(WORKSPACES_DIR).join("w-2.json");
        fs::write(&torn, b"{").unwrap();
        checkpoints.remove_leftovers();
        let stays = [&*edited, "cut-short", "named", "unreadable"];
        assert_eq!(left(), &kept(&stays) | &kept(&["empty"]));
        fs::remove_file(torn).unwrap();
        checkpoints.remove_leftovers();
        assert_eq!(left(), kept(&stays));
        assert_eq!(fs::read(&source).unwrap(), b"%PDF-1.7 source");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_document_without_a_name_of_its_own_keeps_the_one_on_its_tab() {
        use crate::store::directory::{DocumentDirectory, Init, Name, Source};

        let root = crate::store::testing::scratch("workspace-tab-name");
        let store = Store::open(&root).unwrap();
        let id = DocumentDirectory::create(
            &store,
            Name::Ext("pdf"),
            None,
            Init::Source {
                source: Source::Bytes(b"%PDF-1.7 new"),
                imported: false,
                open_only: false,
                destination: None,
            },
        )
        .unwrap()
        .id()
        .to_owned();
        let checkpoints = Checkpoints::new(store);
        let restored = |shown: &str| {
            let mut stored = window(1, &[("tab-a", Some(&id), None)]);
            let tab = &mut stored.workspace.tabs[0];
            tab.file_name = Some(shown.into());
            tab.source_ref = None;
            tab.requires_save_as_on_first_save = Some(true);
            checkpoints.write("w-1", &stored).unwrap();
            let claim = checkpoints.plan_claim().unwrap();
            claim.windows[0].workspace.tabs[0].file_name.clone()
        };
        assert_eq!(
            restored("new-document.pdf").as_deref(),
            Some("new-document.pdf")
        );
        assert_eq!(
            restored("../new-document.pdf").as_deref(),
            Some(RECOVERED_NAME)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checkpoints_on_disk_are_written_whole_and_found_unsaved_work_is_offered() {
        let root = crate::store::testing::scratch("workspace-checkpoints");
        let checkpoints = Checkpoints::new(Store::open(&root).unwrap());
        let stored = window(1, &[("tab-a", Some("doc-a"), None)]);
        checkpoints.write("w-1", &stored).unwrap();
        fs::write(root.join(WORKSPACES_DIR).join("w-2.json.abc.tmp"), b"{").unwrap();
        fs::write(root.join(WORKSPACES_DIR).join("w-3.json"), b"{").unwrap();
        let found = checkpoints.read_all().unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].1, Ok(Some(stored)));
        assert!(found[1].1.is_err());
        assert!(checkpoints.write("../escape", &window(1, &[])).is_err());
        checkpoints.remove("w-1").unwrap();
        checkpoints.remove("w-1").unwrap();
        assert!(!holds_unsaved_work(&root, "doc-missing"));
        let doc = root.join(DOCUMENTS_DIR).join("doc-u");
        fs::create_dir_all(&doc).unwrap();
        // `left_out` keeps such a directory, and tells of it. A window that names it just opens its file.
        fs::write(doc.join(MANIFEST_NAME), b"").unwrap();
        assert!(!holds_unsaved_work(&root, "doc-u"));
        assert_eq!(checkpoints.unshown(&BTreeSet::new()), []);
        fs::write(doc.join(MANIFEST_NAME), b"not json").unwrap();
        assert!(holds_unsaved_work(&root, "doc-u"));
        // #1609: a corrupt manifest no checkpoint names is offered, so its loss is reported.
        let offered = checkpoints.unshown(&BTreeSet::new());
        assert_eq!(
            offered,
            [Recovered {
                directory: "doc-u".into(),
                file_name: RECOVERED_NAME.into(),
                source_ref: None,
                requires_save_as: true,
            }]
        );
        assert_eq!(fs::read(doc.join(MANIFEST_NAME)).unwrap(), b"not json");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unadopted_save_as_then_clean_close_settles_without_reopening_tab() {
        use crate::store::{
            directory::{Change, DraftsAfter, Init, Mutation, Name, SaveOptions, Source},
            drill::testing as hooks,
        };

        let root = crate::store::testing::scratch("unadopted-save-as-settles");
        let root = fs::canonicalize(&root).unwrap_or(root);
        let store = Store::open(&root.join("store")).unwrap();
        let checkpoints = Checkpoints::new(store.clone());

        let original = root.join("original.pdf");
        let copy = root.join("copy.pdf");
        let bytes = b"%PDF-1.7 saved-as-bytes\n%%EOF\n";
        fs::write(&original, b"%PDF-1.7 original\n%%EOF\n").unwrap();

        let mut dir = DocumentDirectory::create(
            &store,
            Name::File("original.pdf"),
            None,
            Init::Destination(&original),
        )
        .unwrap();
        let id = dir.id().to_owned();
        let _ = dir
            .mutate(
                None,
                Mutation {
                    change: Change::Rewrite {
                        source: Source::Bytes(bytes),
                        imported: false,
                        open_only: false,
                        destination: None,
                    },
                    drafts: DraftsAfter::Clear,
                    inherit_text_identity: false,
                },
            )
            .unwrap();
        let revision = dir.state().current.unwrap().id;

        // Write Save As target `copy` but fail before manifest acknowledgment, leaving the
        // `pending_publish` receipt on disk while `copy` holds the saved bytes.
        hooks::on("s5-before-acknowledge", || {
            Err(std::io::Error::other("stop"))
        });
        let saved = dir.save(SaveOptions {
            expected: Some(revision),
            save_as: Some(&copy),
            ..SaveOptions::default()
        });
        hooks::clear();
        assert!(saved.is_err());
        assert!(dir.snapshot().pending_publish.is_some());
        drop(dir);

        // User closed the tab cleanly: no window checkpoint names `id`. Next start settles the
        // receipt, removes the leftover directory, and does NOT reopen a tab the user closed.
        checkpoints.remove_leftovers();
        let claim = checkpoints.plan_claim().unwrap();
        assert!(
            claim.windows.is_empty(),
            "settled unadopted Save As with no unsaved work must not reopen a closed tab"
        );
        assert!(
            !store.root().join(DOCUMENTS_DIR).join(&id).exists(),
            "settled clean directory should be removed"
        );
        assert_eq!(fs::read(&copy).unwrap(), bytes);

        // Positive control: if unsaved drafts still exist alongside an unsettled publish receipt,
        // recovery settles the receipt but still offers the tab for the unsaved drafts.
        let copy2 = root.join("copy2.pdf");
        let mut dir2 = DocumentDirectory::create(
            &store,
            Name::File("original.pdf"),
            None,
            Init::Destination(&original),
        )
        .unwrap();
        let id2 = dir2.id().to_owned();
        hooks::on("s5-before-acknowledge", || {
            Err(std::io::Error::other("stop"))
        });
        let _ = dir2.save(SaveOptions {
            commit: Some(Mutation {
                change: Change::Rewrite {
                    source: Source::Bytes(bytes),
                    imported: false,
                    open_only: false,
                    destination: None,
                },
                drafts: DraftsAfter::Replace(json!({"unsaved": true})),
                inherit_text_identity: false,
            }),
            save_as: Some(&copy2),
            ..SaveOptions::default()
        });
        hooks::clear();
        assert!(dir2.snapshot().pending_publish.is_some());
        drop(dir2);

        let claim2 = checkpoints.plan_claim().unwrap();
        assert_eq!(
            claim2.documents(),
            1,
            "directory with remaining unsaved drafts must still be offered for recovery"
        );
        assert!(store.root().join(DOCUMENTS_DIR).join(&id2).exists());

        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn ordinary_save_as_before_ui_receipt_restores_new_destination_twice() {
        use crate::store::{
            directory::{
                Change, DocumentDirectory, Init, Mutation, Name, SaveOptions, SaveResult, Source,
            },
            publication::Expected,
        };
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(&root.path().join("store")).unwrap();
        let checkpoints = Checkpoints::new(store.clone());
        let source = fsio::resolve_destination(&root.path().join("Original.pdf")).unwrap();
        let target = fsio::resolve_destination(&root.path().join("Published.pdf")).unwrap();
        let original = crate::whiteboard::build_blank_pdf(1);
        let edited = crate::whiteboard::build_blank_pdf(2);
        fs::write(&source, &original).unwrap();
        let mut dir = DocumentDirectory::create(
            &store,
            Name::File("Original.pdf"),
            None,
            Init::Destination(&source),
        )
        .unwrap();
        let id = dir.id().to_owned();
        let mut old = window(1, &[("tab-a", Some(&id), None)]);
        old.workspace.tabs[0].source_ref = Some(source.to_string_lossy().into_owned());
        old.workspace.tabs[0].file_name = Some("Original.pdf".into());
        assert_eq!(old.workspace.tabs[0].requires_save_as_on_first_save, None);
        checkpoints.write("w-source", &old).unwrap();
        let expected = dir.state().current.as_ref().map(|r| r.id);
        assert!(matches!(
            dir.save(SaveOptions {
                expected,
                commit: Some(Mutation::new(Change::Rewrite {
                    source: Source::Bytes(&edited),
                    imported: false,
                    open_only: false,
                    destination: None
                })),
                save_as: Some(&target),
                save_as_expected: Expected::Missing,
                ..Default::default()
            })
            .unwrap(),
            SaveResult::Saved { .. }
        ));
        assert!(!dir.state().dirty);
        assert_eq!(dir.state().destination.as_deref(), target.to_str());
        drop(dir);
        assert_eq!(fs::read(&source).unwrap(), original);
        assert_eq!(fs::read(&target).unwrap(), edited);
        assert_eq!(
            checkpoints.read_all().unwrap()[0]
                .1
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap(),
            &old
        );
        let mut observed = vec![];
        for _ in 0..2 {
            let claim = checkpoints.plan_claim().unwrap();
            checkpoints.remove_leftovers();
            assert_eq!(claim.documents(), 1);
            let tab = &claim.windows[0].workspace.tabs[0];
            observed.push((
                tab.source_ref.clone(),
                tab.file_name.clone(),
                DocumentDirectory::open(&store, &id).is_ok(),
            ));
        }
        assert_eq!(
            observed,
            vec![
                (
                    Some(target.to_string_lossy().into_owned()),
                    Some("Published.pdf".into()),
                    true
                );
                2
            ]
        );
        let corrected = checkpoints.plan_claim().unwrap();
        checkpoints
            .write("w-source", &corrected.windows[0])
            .unwrap();
        checkpoints.remove_leftovers();
        assert!(DocumentDirectory::open(&store, &id).is_err());
        assert_eq!(fs::read(&source).unwrap(), original);
        assert_eq!(fs::read(&target).unwrap(), edited);
    }

    #[test]
    fn ordinary_save_as_keeps_receipt_until_all_linked_windows_record_new_destination() {
        use crate::store::directory::{
            Change, Init, Mutation, Name, SaveOptions, SaveResult, Source,
        };
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(&root.path().join("store")).unwrap();
        let checkpoints = Checkpoints::new(store.clone());
        let source = fsio::resolve_destination(&root.path().join("Original.pdf")).unwrap();
        let target = fsio::resolve_destination(&root.path().join("Published.pdf")).unwrap();
        let original = crate::whiteboard::build_blank_pdf(1);
        let edited = crate::whiteboard::build_blank_pdf(2);
        fs::write(&source, &original).unwrap();
        let mut dir = DocumentDirectory::create(
            &store,
            Name::File("Original.pdf"),
            None,
            Init::Destination(&source),
        )
        .unwrap();
        let id = dir.id().to_owned();
        for (index, window_id, tab_id) in [(1, "w-a", "tab-a"), (2, "w-b", "tab-b")] {
            let mut old = window(index, &[(tab_id, Some(&id), None)]);
            let tab = &mut old.workspace.tabs[0];
            tab.source_ref = Some(source.to_string_lossy().into_owned());
            tab.file_name = Some("Original.pdf".into());
            checkpoints.write(window_id, &old).unwrap();
        }
        assert!(matches!(
            dir.save(SaveOptions {
                commit: Some(Mutation::new(Change::Rewrite {
                    source: Source::Bytes(&edited),
                    imported: false,
                    open_only: false,
                    destination: None
                })),
                save_as: Some(&target),
                save_as_expected: crate::store::publication::Expected::Missing,
                ..Default::default()
            })
            .unwrap(),
            SaveResult::Saved { .. }
        ));
        assert!(!dir.state().dirty);
        drop(dir);
        let claim = checkpoints.plan_claim().unwrap();
        checkpoints.remove_leftovers();
        assert_eq!(claim.documents(), 2);
        for stored in &claim.windows {
            let tab = &stored.workspace.tabs[0];
            assert_eq!(tab.source_ref.as_deref(), target.to_str());
            assert_eq!(tab.file_name.as_deref(), Some("Published.pdf"));
            assert_ne!(tab.requires_save_as_on_first_save, Some(true));
        }
        let receipt = store.root().join(DOCUMENTS_DIR).join(&id);
        assert!(receipt.exists());
        checkpoints.write("w-a", &claim.windows[0]).unwrap();
        checkpoints.remove_leftovers();
        assert!(
            receipt.exists(),
            "the other linked window has not recorded Save As"
        );
        let again = checkpoints.plan_claim().unwrap();
        assert_eq!(again.documents(), 2);
        for stored in &again.windows {
            assert_eq!(
                stored.workspace.tabs[0].source_ref.as_deref(),
                target.to_str()
            );
        }
        checkpoints.write("w-b", &again.windows[1]).unwrap();
        checkpoints.remove_leftovers();
        assert!(!receipt.exists());
        assert_eq!(fs::read(&source).unwrap(), original);
        assert_eq!(fs::read(&target).unwrap(), edited);
    }

    #[test]
    fn ordinary_save_with_equivalent_checkpoint_folder_spelling_removes_clean_directory() {
        use crate::store::directory::{
            Change, Init, Mutation, Name, SaveOptions, SaveResult, Source,
        };
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(&root.path().join("store")).unwrap();
        let checkpoints = Checkpoints::new(store.clone());
        let source = fsio::resolve_destination(&root.path().join("Book.pdf")).unwrap();
        let alias_folder = root.path().join("alias-folder");
        fs::create_dir(&alias_folder).unwrap();
        let alias = alias_folder.join("..").join("Book.pdf");
        assert_ne!(alias, source);
        assert_eq!(fsio::resolve_destination(&alias).unwrap(), source);
        fs::write(&source, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let edited = crate::whiteboard::build_blank_pdf(2);
        let mut dir = DocumentDirectory::create(
            &store,
            Name::File("Book.pdf"),
            None,
            Init::Destination(&source),
        )
        .unwrap();
        let id = dir.id().to_owned();
        let mut old = window(1, &[("tab-a", Some(&id), None)]);
        old.workspace.tabs[0].source_ref = Some(alias.to_string_lossy().into_owned());
        old.workspace.tabs[0].file_name = Some("Book.pdf".into());
        checkpoints.write("w-a", &old).unwrap();
        assert!(matches!(
            dir.save(SaveOptions {
                commit: Some(Mutation::new(Change::Rewrite {
                    source: Source::Bytes(&edited),
                    imported: false,
                    open_only: false,
                    destination: None
                })),
                ..Default::default()
            })
            .unwrap(),
            SaveResult::Saved { .. }
        ));
        assert!(!dir.state().dirty);
        drop(dir);
        let claim = checkpoints.plan_claim().unwrap();
        assert_eq!(claim.windows[0].workspace.tabs[0], old.workspace.tabs[0]);
        checkpoints.remove_leftovers();
        assert!(!store.root().join(DOCUMENTS_DIR).join(&id).exists());
        assert_eq!(fs::read(&alias).unwrap(), edited);
    }
}
