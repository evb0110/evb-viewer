//! Documents open at the last clean quit, offered once on the next clean Start
//! page. Kept separate from crash recovery checkpoints in `document-store/workspaces/`.
use super::{
    layout::Node as LayoutNode,
    model::{Model, Pane, new_id},
};
use crate::{bounded_json, layout::Anchor, store::fsio};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
};

pub const FILE: &str = "last-session.json";
const VERSION: u32 = 1;
const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastSession {
    pub version: u32,
    pub windows: Vec<LastWindow>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastWindow {
    pub layout: LayoutNode,
    pub panes: Vec<LastPane>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_pane_id: Option<String>,
    pub tabs: Vec<LastTab>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastPane {
    pub pane_id: String,
    pub tab_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tab_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastTab {
    pub tab_id: String,
    pub pane_id: String,
    #[serde(rename = "originalPath")]
    pub path: PathBuf,
    pub file_name: String,
    pub current_page: usize,
    pub zoom: f64,
    pub zoom_mode: String,
    pub continuous_scroll: bool,
    pub view_mode: String,
    pub view_rotation: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<Anchor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_modified_at_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_witness: Option<String>,
}

/// Source-file identity captured for a `LastTab` so reopening a replaced or shorter file at the
/// same path falls back to page 1 instead of clamping onto the wrong page.
#[derive(Clone, Debug, PartialEq)]
pub struct LastTabIdentity {
    pub page_count: Option<usize>,
    pub source_size: Option<u64>,
    pub source_modified_at_ms: Option<f64>,
    pub source_witness: Option<String>,
}

impl LastTabIdentity {
    pub fn from_witness(witness: &str, page_count: Option<usize>) -> Self {
        let version = crate::workspace::recent::version_of(witness);
        Self {
            page_count: page_count.filter(|count| *count > 0),
            source_size: version.map(|(size, _)| size),
            source_modified_at_ms: version.map(|(_, modified)| modified),
            source_witness: Some(witness.to_owned()),
        }
    }

    pub fn from_last_tab(tab: &LastTab) -> Self {
        Self {
            page_count: tab.page_count.filter(|count| *count > 0),
            source_size: tab.source_size,
            source_modified_at_ms: tab.source_modified_at_ms,
            source_witness: tab.source_witness.clone(),
        }
    }

    /// True only when the freshly opened file has the same identity and page count and still
    /// contains `saved_page`. Pure in-memory comparison with zero disk I/O.
    pub fn matches(
        &self,
        path: &Path,
        opened_fact: &str,
        opened_pages: usize,
        saved_page: usize,
    ) -> bool {
        if opened_pages == 0 || !(1..=opened_pages).contains(&saved_page) {
            return false;
        }
        if let Some(expected_pages) = self.page_count
            && expected_pages != opened_pages
        {
            return false;
        }
        crate::workspace::recent::same_source_fact(
            path,
            self.source_size,
            self.source_modified_at_ms,
            self.source_witness.as_deref(),
            opened_fact,
        )
    }
}

impl LastSession {
    pub fn from_windows(windows: Vec<LastWindow>) -> Option<Self> {
        Self {
            version: VERSION,
            windows,
        }
        .normalize()
    }

    pub fn load(profile: Option<&Path>) -> Option<Self> {
        let path = profile?.join(FILE);
        let loaded = match crate::store::replace::read_recovered(&path, || read(&path)) {
            Ok(Some(session)) => session,
            Ok(None) => return None,
            Err(error) => {
                stderr_line!("evb-viewer-next: cannot read last session: {error}");
                return None;
            }
        };
        loaded.normalize()
    }

    /// Removes `last-session.json` after settling any cut atomic-replacement journal/backup so a
    /// later launch cannot recover cleared paths.
    pub fn clear(profile: &Path) -> io::Result<()> {
        let path = profile.join(FILE);
        crate::store::replace::recover(&path)?;
        match fs::remove_file(&path) {
            Err(error) if !fsio::is_missing(&error) => return Err(error),
            _ => {}
        }
        let journal = crate::store::replace::journal_path(&path);
        match fs::symlink_metadata(&journal) {
            Err(error) if fsio::is_missing(&error) => Ok(()),
            Err(error) => Err(error),
            Ok(_) => Err(io::Error::other(format!(
                "last session replacement journal still exists: {}",
                journal.display()
            ))),
        }
    }

    pub fn save(profile: &Path, session: Option<&Self>) -> io::Result<()> {
        let path = profile.join(FILE);
        match session.and_then(|session| session.clone().normalize()) {
            Some(session) => {
                crate::store::replace::recover(&path)?;
                fsio::write_atomic(&path, &serde_json::to_vec_pretty(&session)?)
            }
            None => Self::clear(profile),
        }
    }

    /// Distinct document paths in window and pane order.
    pub fn document_paths(&self) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        let mut paths = Vec::new();
        for window in &self.windows {
            for tab in &window.tabs {
                if seen.insert(tab.path.clone()) {
                    paths.push(tab.path.clone());
                }
            }
        }
        paths
    }

    /// Distinct document display names in window and pane order.
    pub fn document_names(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut names = Vec::new();
        for window in &self.windows {
            for tab in &window.tabs {
                if seen.insert(tab.path.clone()) {
                    names.push(tab.display_name());
                }
            }
        }
        names
    }

    pub fn document_count(&self) -> usize {
        self.document_paths().len()
    }

    /// Drops tabs whose files sit in `missing`, collapsing empty panes and windows.
    pub fn without_missing(&self, missing: &HashSet<PathBuf>) -> Vec<LastWindow> {
        self.windows
            .iter()
            .filter_map(|window| {
                let mut filtered = window.clone();
                filtered.tabs.retain(|tab| !missing.contains(&tab.path));
                filtered.normalize()
            })
            .collect()
    }

    /// Returns a session without any tab referencing a path in `paths`, or `None` if empty.
    pub fn without_paths(&self, paths: &HashSet<PathBuf>) -> Option<Self> {
        Self::from_windows(self.without_missing(paths))
    }

    /// Keeps only tabs whose paths are in `keep`, collapsing empty panes and windows.
    pub fn only_paths(&self, keep: &HashSet<PathBuf>) -> Vec<LastWindow> {
        self.windows
            .iter()
            .filter_map(|window| {
                let mut filtered = window.clone();
                filtered.tabs.retain(|tab| keep.contains(&tab.path));
                filtered.normalize()
            })
            .collect()
    }

    /// Keeps `tab` in the offer when a cold last-session tab later fails to open.
    pub fn with_retained_tab(existing: Option<&Self>, mut tab: LastTab) -> Option<Self> {
        if let Some(current) = existing
            && current
                .windows
                .iter()
                .any(|window| window.tabs.iter().any(|entry| entry.path == tab.path))
        {
            return Some(current.clone());
        }
        let pane_id = new_id("pane");
        let tab_id = new_id("tab");
        tab.pane_id = pane_id.clone();
        tab.tab_id = tab_id.clone();
        let single = LastWindow {
            layout: LayoutNode::leaf(&pane_id),
            panes: vec![LastPane {
                pane_id,
                tab_ids: vec![tab_id.clone()],
                active_tab_id: Some(tab_id),
            }],
            active_pane_id: None,
            tabs: vec![tab],
        };
        let mut windows = existing
            .map(|session| session.windows.clone())
            .unwrap_or_default();
        windows.push(single);
        Self::from_windows(windows)
    }

    fn normalize(self) -> Option<Self> {
        if self.version != VERSION {
            return None;
        }
        let windows: Vec<_> = self
            .windows
            .into_iter()
            .filter_map(LastWindow::normalize)
            .collect();
        (!windows.is_empty()).then_some(Self {
            version: VERSION,
            windows,
        })
    }
}

impl LastWindow {
    fn normalize(self) -> Option<Self> {
        let mut by_id: HashMap<String, LastTab> = HashMap::new();
        for mut tab in self.tabs {
            if tab.tab_id.is_empty()
                || !tab.path.is_absolute()
                || !bounded_json::is_place(&tab.path.to_string_lossy())
                || tab.current_page == 0
                || !tab.zoom.is_finite()
                || tab.zoom <= 0.0
                || tab.view_rotation % 90 != 0
                || tab.view_rotation >= 360
            {
                continue;
            }
            if tab.file_name.trim().is_empty() {
                tab.file_name = tab.display_name();
            }
            if tab.page_count == Some(0) {
                tab.page_count = None;
            }
            if tab
                .source_modified_at_ms
                .is_some_and(|modified| !modified.is_finite())
            {
                tab.source_modified_at_ms = None;
            }
            by_id.entry(tab.tab_id.clone()).or_insert(tab);
        }
        if by_id.is_empty() {
            return None;
        }
        let panes: Vec<Pane> = self
            .panes
            .into_iter()
            .filter_map(|pane| {
                let tabs: Vec<String> = pane
                    .tab_ids
                    .into_iter()
                    .filter(|id| by_id.contains_key(id))
                    .collect();
                if tabs.is_empty() {
                    return None;
                }
                Some(Pane {
                    id: pane.pane_id,
                    active: pane.active_tab_id,
                    tabs,
                })
            })
            .collect();
        let model = Model::restore(Some(self.layout), panes, self.active_pane_id.as_deref())?;
        let mut tabs = Vec::new();
        let mut panes = Vec::new();
        for pane in &model.panes {
            let mut pane_tabs = Vec::new();
            for tab_id in &pane.tabs {
                if let Some(mut tab) = by_id.remove(tab_id) {
                    tab.pane_id = pane.id.clone();
                    pane_tabs.push(tab_id.clone());
                    tabs.push(tab);
                }
            }
            if !pane_tabs.is_empty() {
                let active = pane
                    .active
                    .as_ref()
                    .filter(|id| pane_tabs.contains(id))
                    .cloned()
                    .or_else(|| pane_tabs.first().cloned());
                panes.push(LastPane {
                    pane_id: pane.id.clone(),
                    tab_ids: pane_tabs,
                    active_tab_id: active,
                });
            }
        }
        if tabs.is_empty() || panes.is_empty() {
            return None;
        }
        Some(Self {
            layout: model.layout,
            panes,
            active_pane_id: Some(model.active_pane),
            tabs,
        })
    }

    /// Rebuilds the window's pane model and tabs with fresh pane/tab ids so it can be
    /// applied to a clean workspace window without colliding with live ids.
    pub fn into_model_and_tabs(self) -> Option<(Model, Vec<LastTab>)> {
        let normalized = self.normalize()?;
        let pane_map: HashMap<String, String> = normalized
            .panes
            .iter()
            .map(|pane| (pane.pane_id.clone(), new_id("pane")))
            .collect();
        let tab_map: HashMap<String, String> = normalized
            .tabs
            .iter()
            .map(|tab| (tab.tab_id.clone(), new_id("tab")))
            .collect();
        let layout = remap_layout(normalized.layout, &pane_map);
        let panes: Vec<Pane> = normalized
            .panes
            .into_iter()
            .filter_map(|pane| {
                let id = pane_map.get(&pane.pane_id)?.clone();
                let tabs: Vec<String> = pane
                    .tab_ids
                    .iter()
                    .filter_map(|tab| tab_map.get(tab).cloned())
                    .collect();
                let active = pane
                    .active_tab_id
                    .as_ref()
                    .and_then(|tab| tab_map.get(tab).cloned());
                Some(Pane { id, tabs, active })
            })
            .collect();
        let active_pane = normalized
            .active_pane_id
            .as_ref()
            .and_then(|id| pane_map.get(id))
            .map(String::as_str);
        let model = Model::restore(Some(layout), panes, active_pane)?;
        let tabs: Vec<LastTab> = normalized
            .tabs
            .into_iter()
            .filter_map(|mut tab| {
                tab.tab_id = tab_map.get(&tab.tab_id)?.clone();
                tab.pane_id = pane_map.get(&tab.pane_id)?.clone();
                Some(tab)
            })
            .collect();
        Some((model, tabs))
    }
}

impl LastTab {
    pub fn display_name(&self) -> String {
        let trimmed = self.file_name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
        self.path
            .file_name()
            .map(|name| bounded_json::shown(&name.to_string_lossy()).into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| bounded_json::shown(&self.path.to_string_lossy()).into_owned())
    }
}

fn remap_layout(node: LayoutNode, pane_map: &HashMap<String, String>) -> LayoutNode {
    match node {
        LayoutNode::Leaf { pane_id } => LayoutNode::Leaf {
            pane_id: pane_map.get(&pane_id).cloned().unwrap_or(pane_id),
        },
        LayoutNode::Split {
            orientation,
            ratio,
            first,
            second,
            ..
        } => LayoutNode::Split {
            id: new_id("split"),
            orientation,
            ratio,
            first: Box::new(remap_layout(*first, pane_map)),
            second: Box::new(remap_layout(*second, pane_map)),
        },
    }
}

fn read(path: &Path) -> io::Result<LastSession> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return Err(fsio::invalid("invalid last session file"));
    }
    bounded_json::from_slice::<LastSession>(&fs::read(path)?)
        .map_err(|_| fsio::invalid("unsupported last session file"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::layout::Orientation;

    fn sample_tab(tab_id: &str, pane_id: &str, path: PathBuf, page: usize, zoom: f64) -> LastTab {
        LastTab {
            tab_id: tab_id.into(),
            pane_id: pane_id.into(),
            file_name: path.file_name().unwrap().to_string_lossy().into_owned(),
            path,
            current_page: page,
            zoom,
            zoom_mode: "custom".into(),
            continuous_scroll: true,
            view_mode: "single".into(),
            view_rotation: 0,
            anchor: Some(Anchor::page_start(page)),
            page_count: Some(20),
            source_size: Some(128),
            source_modified_at_ms: Some(1_700_000_000_000.0),
            source_witness: Some("file-v2:128:1700000000000000000:1:42".into()),
        }
    }

    #[test]
    fn round_trips_split_session_and_clears_when_empty() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("alpha.pdf");
        let b = dir.path().join("beta.pdf");
        let split = LayoutNode::Split {
            id: "split-1".into(),
            orientation: Orientation::Horizontal,
            ratio: 0.45,
            first: Box::new(LayoutNode::leaf("pane-a")),
            second: Box::new(LayoutNode::leaf("pane-b")),
        };
        let window = LastWindow {
            layout: split,
            panes: vec![
                LastPane {
                    pane_id: "pane-a".into(),
                    tab_ids: vec!["tab-1".into()],
                    active_tab_id: Some("tab-1".into()),
                },
                LastPane {
                    pane_id: "pane-b".into(),
                    tab_ids: vec!["tab-2".into()],
                    active_tab_id: Some("tab-2".into()),
                },
            ],
            active_pane_id: Some("pane-b".into()),
            tabs: vec![
                sample_tab("tab-1", "pane-a", a.clone(), 4, 1.25),
                sample_tab("tab-2", "pane-b", b.clone(), 9, 1.5),
            ],
        };
        let session = LastSession::from_windows(vec![window]).unwrap();
        assert_eq!(session.document_count(), 2);
        assert_eq!(session.document_names(), vec!["alpha.pdf", "beta.pdf"]);

        LastSession::save(dir.path(), Some(&session)).unwrap();
        assert!(dir.path().join(FILE).exists());
        assert_eq!(LastSession::load(Some(dir.path())), Some(session));
        assert_eq!(LastSession::load(None), None);

        LastSession::save(dir.path(), None).unwrap();
        assert!(!dir.path().join(FILE).exists());
        assert_eq!(LastSession::load(Some(dir.path())), None);
    }

    #[test]
    fn without_missing_prunes_empty_panes_and_counts_distinct_documents() {
        let dir = tempfile::tempdir().unwrap();
        let keep = dir.path().join("keep.pdf");
        let gone = dir.path().join("gone.pdf");
        let split = LayoutNode::Split {
            id: "split-1".into(),
            orientation: Orientation::Horizontal,
            ratio: 0.5,
            first: Box::new(LayoutNode::leaf("pane-a")),
            second: Box::new(LayoutNode::leaf("pane-b")),
        };
        let window = LastWindow {
            layout: split,
            panes: vec![
                LastPane {
                    pane_id: "pane-a".into(),
                    tab_ids: vec!["tab-1".into(), "tab-2".into()],
                    active_tab_id: Some("tab-2".into()),
                },
                LastPane {
                    pane_id: "pane-b".into(),
                    tab_ids: vec!["tab-3".into()],
                    active_tab_id: Some("tab-3".into()),
                },
            ],
            active_pane_id: Some("pane-b".into()),
            tabs: vec![
                sample_tab("tab-1", "pane-a", keep.clone(), 3, 1.0),
                sample_tab("tab-2", "pane-a", keep.clone(), 7, 1.2),
                sample_tab("tab-3", "pane-b", gone.clone(), 5, 1.0),
            ],
        };
        let session = LastSession::from_windows(vec![window]).unwrap();
        // Same path in two tabs counts as one document in the Start summary.
        assert_eq!(session.document_count(), 2);
        assert_eq!(session.document_names(), vec!["keep.pdf", "gone.pdf"]);

        let missing: HashSet<PathBuf> = [gone].into_iter().collect();
        let surviving = session.without_missing(&missing);
        assert_eq!(surviving.len(), 1);
        assert_eq!(surviving[0].panes.len(), 1);
        assert_eq!(surviving[0].tabs.len(), 2);
        assert_eq!(surviving[0].layout, LayoutNode::leaf("pane-a"));
        assert_eq!(surviving[0].active_pane_id.as_deref(), Some("pane-a"));

        let (model, tabs) = surviving[0].clone().into_model_and_tabs().unwrap();
        assert_eq!(model.panes.len(), 1);
        assert_eq!(tabs.len(), 2);
        assert_ne!(tabs[0].tab_id, "tab-1");
        assert_eq!(
            model.panes[0].tabs,
            vec![tabs[0].tab_id.clone(), tabs[1].tab_id.clone()]
        );
    }

    #[test]
    fn corrupt_or_non_absolute_entries_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(FILE), b"{not valid json").unwrap();
        assert_eq!(LastSession::load(Some(dir.path())), None);

        let relative = LastWindow {
            layout: LayoutNode::leaf("pane-a"),
            panes: vec![LastPane {
                pane_id: "pane-a".into(),
                tab_ids: vec!["tab-1".into()],
                active_tab_id: Some("tab-1".into()),
            }],
            active_pane_id: Some("pane-a".into()),
            tabs: vec![LastTab {
                tab_id: "tab-1".into(),
                pane_id: "pane-a".into(),
                path: PathBuf::from("relative/doc.pdf"),
                file_name: "doc.pdf".into(),
                current_page: 2,
                zoom: 1.0,
                zoom_mode: "fit-width".into(),
                continuous_scroll: true,
                view_mode: "single".into(),
                view_rotation: 0,
                anchor: None,
                page_count: None,
                source_size: None,
                source_modified_at_ms: None,
                source_witness: None,
            }],
        };
        assert_eq!(LastSession::from_windows(vec![relative]), None);
    }

    #[test]
    fn clear_settles_cut_replacement_journal_and_rejects_corrupt_journal() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let a = dir.path().join("secret.pdf");
        let saved = LastSession::from_windows(vec![LastWindow {
            layout: LayoutNode::leaf("pane-a"),
            panes: vec![LastPane {
                pane_id: "pane-a".into(),
                tab_ids: vec!["tab-1".into()],
                active_tab_id: Some("tab-1".into()),
            }],
            active_pane_id: Some("pane-a".into()),
            tabs: vec![sample_tab("tab-1", "pane-a", a, 4, 1.25)],
        }])
        .unwrap();
        let old_bytes = serde_json::to_vec_pretty(&saved).unwrap();

        // 1. Cut atomic replacement (file missing, backup + journal present): clear must settle
        //    the journal/backup and delete everything so a later load finds nothing.
        let (backup, journal) =
            crate::store::replace::write_cut_01637_replace(&file, &old_bytes, b"{}");
        assert!(!file.exists());
        assert!(backup.exists());
        assert!(journal.exists());

        LastSession::clear(dir.path()).unwrap();
        assert!(!file.exists());
        assert!(!backup.exists());
        assert!(!journal.exists());
        assert_eq!(LastSession::load(Some(dir.path())), None);

        // 2. Unsettleable/corrupt journal: clear must return Err rather than silently succeeding.
        let blocked = tempfile::tempdir().unwrap();
        let blocked_file = blocked.path().join(FILE);
        let (blocked_backup, blocked_journal) =
            crate::store::replace::write_cut_01637_replace(&blocked_file, &old_bytes, b"{}");
        fs::remove_file(&blocked_backup).unwrap();
        assert!(blocked_journal.exists());
        assert!(
            LastSession::clear(blocked.path()).is_err(),
            "clear must report failure when cut replacement journal cannot be settled"
        );
    }

    #[test]
    fn last_tab_identity_rejects_replaced_shorter_or_unverified_files() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("doc.pdf");
        fs::write(&pdf, b"original-bytes-v1").unwrap();
        let fact_v1 = crate::store::witness::path_fact(&pdf).unwrap().unwrap();
        let id = LastTabIdentity::from_witness(&fact_v1, Some(10));

        assert!(id.matches(&pdf, &fact_v1, 10, 7));
        // Shorter file or different page count: must reject.
        assert!(!id.matches(&pdf, &fact_v1, 4, 4));
        assert!(!id.matches(&pdf, &fact_v1, 12, 7));
        // Replaced file bytes/identity: must reject.
        fs::write(&pdf, b"replaced").unwrap();
        let fact_v2 = crate::store::witness::path_fact(&pdf).unwrap().unwrap();
        assert!(!id.matches(&pdf, &fact_v2, 10, 7));
        // Unverified identity (missing size/mtime/witness): must reject.
        let unverified = LastTabIdentity {
            page_count: Some(10),
            source_size: None,
            source_modified_at_ms: None,
            source_witness: None,
        };
        assert!(!unverified.matches(&pdf, &fact_v1, 10, 7));
    }
}
