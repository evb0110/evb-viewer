//! What the MCP tools see of a window, as typed state, and the commands they
//! may run. The UI thread answers through `Workspace`; checks use a double.
//!
//! A document's identity is its shared document (`instance`) and `content`,
//! a token that changes with an edit or an undo, and not with a Save. A command
//! may carry a `Guard`. The UI thread compares the guard with the live tab in
//! the same step that applies the effect, so an effect never lands on a
//! document the user replaced, nor a change on one they edited in the meantime.
use super::{http::Cancel, scope::Turn};
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Empty,
    Pdf,
    Djvu,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Pdf => "pdf",
            Self::Djvu => "djvu",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TabView {
    pub tab_id: String,
    pub pane_id: Option<String>,
    pub file_name: Option<String>,
    pub path: Option<PathBuf>,
    pub picture_source: bool,
    pub kind: Kind,
    pub undo: Option<String>,
    pub dirty: bool,
    pub saving: bool,
    pub opening: bool,
    pub open_error: bool,
    pub current_page: Option<u64>,
    pub total_pages: Option<u64>,
    /// Immutable label ranges captured with the tab's content, for guarded reads only.
    pub page_labels: Option<crate::page_labels::PageLabels>,
    /// The shared document's process-unique key.
    pub instance: Option<u64>,
    /// What the document says: an edit changes it, a Save does not.
    pub content: Option<String>,
    /// Its view is reading the document's new bytes.
    pub reopening: bool,
}

impl TabView {
    pub fn has_document(&self) -> bool {
        self.kind != Kind::Empty && (self.file_name.is_some() || self.path.is_some())
    }

    pub fn guard(&self) -> Guard {
        Guard {
            tab_id: self.tab_id.clone(),
            instance: self.instance,
            content: self.content.clone(),
        }
    }

    pub fn to_json(&self) -> Value {
        let readiness = match self.kind {
            Kind::Empty => json!({"status": "empty", "reasons": [], "recommendations": []}),
            Kind::Pdf => json!({"status": "unknown", "reasons": [], "recommendations": []}),
            Kind::Djvu => json!({"status": "needs-preparation",
                "reasons": ["DjVu text can be read and searched directly, but editing, annotations, bookmarks, page labels, and OCR require PDF conversion."],
                "recommendations": [{"id": "convert-to-pdf", "title": "Convert to PDF",
                    "reason": "Convert the DjVu document to PDF before editing, annotating, or running OCR."}]}),
        };
        let path = self.path.as_ref().map(|p| p.to_string_lossy().into_owned());
        let identity = self
            .content
            .as_ref()
            .zip(path.as_ref())
            .map(|(token, path)| json!({"version": 1, "documentRef": path, "token": token}));
        let mut tab = json!({
            "tabId": self.tab_id,
            "paneId": self.pane_id,
            "fileName": self.file_name,
            "originalPath": path,
            "documentInstanceId": self.instance.map(|k| format!("native-{k}")),
            "documentIdentity": identity,
            "isDirty": self.dirty,
            "kind": self.kind.name(),
            "workspaceAttached": self.has_document() && !self.opening,
            "hasPdf": self.kind == Kind::Pdf,
            "isDjvu": self.kind == Kind::Djvu,
            "isOpeningDocument": self.opening,
            "hasOpenError": self.open_error,
            "currentPage": self.current_page,
            "totalPages": self.total_pages,
            "readiness": readiness,
        });
        if let Some(step) = &self.undo {
            tab["undo"] = json!(step);
        }
        tab
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PaneView {
    pub pane_id: String,
    pub tab_ids: Vec<String>,
    pub active_tab: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkspaceView {
    pub window: u64,
    pub active_pane: Option<String>,
    pub active_tab: Option<String>,
    pub panes: Vec<PaneView>,
    pub tabs: Vec<TabView>,
    pub recent: Vec<(String, PathBuf)>,
}

impl WorkspaceView {
    pub fn tab(&self, id: &str) -> Option<&TabView> {
        self.tabs.iter().find(|t| t.tab_id == id)
    }

    pub fn to_json(&self) -> Value {
        let documents = self.tabs.iter().filter(|t| t.has_document()).count();
        let active = self
            .active_tab
            .as_deref()
            .and_then(|id| self.tab(id))
            .filter(|t| t.has_document());
        let mode = match (documents, active) {
            (0, _) => "empty-workspace",
            (_, Some(_)) => "open-document",
            _ => "documents-open-no-active-document",
        };
        let reference = active.map(|t| {
            let tab = t.to_json();
            json!({"tabId": tab["tabId"], "paneId": tab["paneId"], "fileName": tab["fileName"],
                "originalPath": tab["originalPath"], "documentInstanceId": tab["documentInstanceId"],
                "documentIdentity": tab["documentIdentity"], "kind": tab["kind"]})
        });
        let captured = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        json!({
            "capturedAt": iso(captured),
            "windowId": self.window,
            "activePaneId": self.active_pane,
            "activeTabId": self.active_tab,
            "summary": {
                "mode": mode,
                "activeDocument": reference,
                "documentCount": documents,
                "recentFileCount": self.recent.len(),
                "recentFilesResolved": true,
            },
            "panes": self.panes.iter().map(|p| json!({
                "paneId": p.pane_id, "tabIds": p.tab_ids, "activeTabId": p.active_tab,
            })).collect::<Vec<_>>(),
            "tabs": self.tabs.iter().map(TabView::to_json).collect::<Vec<_>>(),
            "recentFiles": self.recent.iter().map(|(name, path)| json!({
                "fileName": name,
                "originalPath": path.to_string_lossy(),
                "kind": kind_of(path).name(),
            })).collect::<Vec<_>>(),
            "layout": null,
        })
    }

    /// Only the bound tab, as `projectAssistantMcpWorkspaceSnapshot` shows an
    /// embedded turn: switching tabs never exposes another document.
    pub fn project(&self, tab: &str) -> Self {
        let Some(view) = self.tab(tab).cloned() else {
            return Self {
                window: self.window,
                ..Self::default()
            };
        };
        Self {
            window: self.window,
            active_pane: view.pane_id.clone(),
            active_tab: Some(view.tab_id.clone()),
            panes: view
                .pane_id
                .clone()
                .map(|pane_id| PaneView {
                    pane_id,
                    tab_ids: vec![view.tab_id.clone()],
                    active_tab: Some(view.tab_id.clone()),
                })
                .into_iter()
                .collect(),
            tabs: vec![view],
            recent: Vec::new(),
        }
    }
}

pub fn kind_of(path: &std::path::Path) -> Kind {
    if crate::djvu::is_djvu(path) {
        Kind::Djvu
    } else if crate::application::ending(path) == Some("pdf") {
        Kind::Pdf
    } else {
        Kind::Empty
    }
}

fn iso(millis: u64) -> String {
    let secs = millis / 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        millis % 1000
    )
}

/// The document a command was planned against, and what it said then.
#[derive(Clone, Debug, PartialEq)]
pub struct Guard {
    pub tab_id: String,
    pub instance: Option<u64>,
    pub content: Option<String>,
}

impl Guard {
    /// The tab still holds the document. Reading or showing it needs no more: the user may save and edit
    /// while a turn runs.
    pub fn check_document(&self, tab: Option<&TabView>) -> Result<(), String> {
        match tab {
            None => Err("The active assistant document tab is no longer open.".into()),
            Some(tab) if tab.tab_id != self.tab_id || tab.instance != self.instance => Err(
                "Another document replaced the active assistant document before the internal EVB MCP request completed."
                    .into(),
            ),
            Some(_) => Ok(()),
        }
    }

    /// The document also still says what `command` was planned on, when the command changes it.
    pub fn check(&self, tab: Option<&TabView>, command: &Command) -> Result<(), Failure> {
        self.check_document(tab)?;
        match tab {
            Some(tab) if (command.edits() || command.saves_over()) && tab.content != self.content => Err(Failure {
                message: "The document changed since this was planned, for example by an edit of the user. Nothing was done. Read what you need again, then repeat the request."
                    .into(),
                successor: Some(tab.guard()),
            }),
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    ActivateTab {
        tab_id: String,
    },
    GoToPage {
        tab_id: Option<String>,
        page: u64,
    },
    Save {
        tab_id: Option<String>,
    },
    /// One capability of the tab's view, as `runAgentAction` runs it: its input is parsed, a dry run
    /// stops there, and the effect goes through the command a user would run.
    Action {
        tab_id: Option<String>,
        id: String,
        input: Value,
        dry_run: bool,
        /// An embedded turn's: it never brings the tab to the front.
        scoped: bool,
        /// It works on the document, and does not only read or show it.
        edits: bool,
    },
}

impl Command {
    /// It writes over the document's own file without a dialog of its own.
    pub fn saves_over(&self) -> bool {
        match self {
            Self::Save { .. } => true,
            Self::Action { id, dry_run, .. } => !dry_run && id == "file.repair_save",
            _ => false,
        }
    }

    /// Whether this action edits the document rather than publishing it.
    pub fn edits(&self) -> bool {
        matches!(
            self,
            Self::Action {
                edits: true,
                dry_run: false,
                ..
            }
        )
    }

    /// The tab the command names; `None` means the active one.
    pub fn tab(&self) -> Option<&str> {
        match self {
            Self::ActivateTab { tab_id } => Some(tab_id),
            Self::GoToPage { tab_id, .. } | Self::Save { tab_id } | Self::Action { tab_id, .. } => {
                tab_id.as_deref()
            }
        }
    }
}

/// A command's answer, and what the document says when the command itself
/// changed it. The turn that ran it follows that successor (section 12.1).
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub result: Value,
    pub successor: Option<Guard>,
}

/// Why a command did not end as asked. The turn follows `successor` as well: the
/// change it is told of here, or the part of its own that landed.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub message: String,
    pub successor: Option<Guard>,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            message,
            successor: None,
        }
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageTextRead {
    pub page: u64,
    pub text: String,
    pub text_unavailable: bool,
    pub incomplete_text: bool,
}

pub struct SearchWindow {
    pub results: Vec<crate::search::Hit>,
    pub total_available: usize,
    pub truncated: bool,
    pub coverage: Option<crate::search::Coverage>,
}

pub trait Workspace: Send + Sync {
    /// The window an external caller means: the given one or the front one.
    fn view(&self, window: Option<u64>, cancel: &Cancel) -> Result<WorkspaceView, String>;
    fn run(
        &self,
        window: Option<u64>,
        command: Command,
        guard: Option<Guard>,
        turn: &Turn,
        cancel: &Cancel,
    ) -> Result<Outcome, Failure>;
    fn needs_ocr(&self, tab: &TabView, cancel: &Cancel) -> Result<bool, String>;
    /// Extracted text of one-based pages of the tab's document, at its revision.
    fn read_pages(
        &self,
        tab: &TabView,
        pages: &[u64],
        cancel: &Cancel,
    ) -> Result<Vec<PageTextRead>, String>;
    /// The engine's text-layer reply for one one-based page, at the tab's revision.
    fn read_page_data(&self, tab: &TabView, page: u64, cancel: &Cancel) -> Result<Value, String>;
    /// Searches the tab's PDF using `crate::search` at its revision.
    fn search(
        &self,
        tab: &TabView,
        query: crate::search::Query,
        pages: Option<&[u32]>,
        range: std::ops::Range<usize>,
        cancel: &Cancel,
    ) -> Result<SearchWindow, String>;
}

#[cfg(test)]
pub mod double {
    //! A workspace in memory, for the protocol, scope and late-effect checks.
    use super::*;
    use std::sync::Mutex;

    type Interleave = Mutex<Option<Box<dyn FnOnce(&mut WorkspaceView) + Send>>>;

    pub struct Fake {
        pub view: Mutex<WorkspaceView>,
        /// Runs between the guard's planning and its check: the user's action.
        pub interleave: Interleave,
        pub after_page_read: Interleave,
        pub applied: Mutex<Vec<Command>>,
        pub bookmarks: Mutex<Vec<Value>>,
        /// The text layer every page reads as.
        pub page_data: Mutex<Option<Value>>,
        pub indexed_hits: Mutex<Option<Vec<crate::search::Hit>>>,
        /// Optional per-page text overrides for tests.
        pub page_texts: Mutex<std::collections::HashMap<u64, String>>,
        /// Pages whose text extraction declined (`{"kind":"unsupported"}`).
        pub unavailable_pages: Mutex<std::collections::HashSet<u64>>,
        /// Pages whose text extraction omitted unmapped glyphs.
        pub incomplete_pages: Mutex<std::collections::HashSet<u64>>,
    }

    pub fn tab(id: &str, name: &str, content: &str) -> TabView {
        TabView {
            tab_id: id.into(),
            pane_id: Some("pane-1".into()),
            file_name: Some(name.into()),
            path: Some(PathBuf::from(format!("/books/{name}"))),
            picture_source: false,
            kind: Kind::Pdf,
            undo: None,
            dirty: false,
            saving: false,
            opening: false,
            open_error: false,
            current_page: Some(1),
            total_pages: Some(4),
            page_labels: Some(crate::page_labels::PageLabels::default()),
            instance: Some(id.len() as u64),
            content: Some(content.into()),
            reopening: false,
        }
    }

    impl Fake {
        /// The capabilities the double treats as document edits.
        const WRITES: &[&str] = &[
            "bookmarks.apply_plan",
            "bookmarks.update",
            "bookmarks.delete_batch",
            "bookmarks.set_style",
            "annotation.create_text_markup",
            "annotation.create_note_at_point",
            "history.undo",
        ];

        pub fn new(tabs: Vec<TabView>) -> Self {
            Self {
                view: Mutex::new(WorkspaceView {
                    window: 1,
                    active_pane: Some("pane-1".into()),
                    active_tab: tabs.first().map(|t| t.tab_id.clone()),
                    panes: vec![PaneView {
                        pane_id: "pane-1".into(),
                        tab_ids: tabs.iter().map(|t| t.tab_id.clone()).collect(),
                        active_tab: tabs.first().map(|t| t.tab_id.clone()),
                    }],
                    tabs,
                    recent: Vec::new(),
                }),
                interleave: Mutex::new(None),
                after_page_read: Mutex::new(None),
                applied: Mutex::new(Vec::new()),
                bookmarks: Mutex::default(),
                page_data: Mutex::new(None),
                indexed_hits: Mutex::new(None),
                page_texts: Mutex::new(std::collections::HashMap::new()),
                unavailable_pages: Mutex::new(std::collections::HashSet::new()),
                incomplete_pages: Mutex::new(std::collections::HashSet::new()),
            }
        }
    }

    impl Workspace for Fake {
        fn view(&self, _: Option<u64>, _: &Cancel) -> Result<WorkspaceView, String> {
            Ok(self.view.lock().unwrap().clone())
        }

        fn run(
            &self,
            _: Option<u64>,
            command: Command,
            guard: Option<Guard>,
            _: &Turn,
            cancel: &Cancel,
        ) -> Result<Outcome, Failure> {
            let mut view = self.view.lock().unwrap();
            if let Some(user) = self.interleave.lock().unwrap().take() {
                user(&mut view);
            }
            if cancel.is_cancelled() {
                return Err("MCP request cancelled.".into());
            }
            let target = command
                .tab()
                .map(str::to_owned)
                .or_else(|| view.active_tab.clone());
            if let Some(guard) = &guard {
                guard.check(target.as_deref().and_then(|id| view.tab(id)), &command)?;
            }
            let applied = command.clone();
            let id = target.ok_or("No active tab is available.")?;
            let tab = view
                .tabs
                .iter_mut()
                .find(|t| t.tab_id == id)
                .ok_or_else(|| format!("Tab {id} is not open."))?;
            let outcome = match command {
                Command::ActivateTab { .. } => {
                    view.active_tab = Some(id.clone());
                    Outcome {
                        result: json!({"ok": true, "activeTabId": id}),
                        successor: None,
                    }
                }
                Command::GoToPage { page, .. } => {
                    tab.current_page = Some(page);
                    Outcome {
                        result: json!({"ok": true, "tabId": id, "page": page}),
                        successor: None,
                    }
                }
                Command::Save { .. } => {
                    tab.dirty = false;
                    Outcome {
                        result: json!({"ok": true, "saved": true}),
                        successor: None,
                    }
                }
                // A write changes the content as an edit does; a read or a dry run does not.
                Command::Action {
                    id, input, dry_run, ..
                } => {
                    let writes = !dry_run && Fake::WRITES.contains(&id.as_str());
                    let mut result = json!({"ok": true, "actionId": id, "tabId": tab.tab_id,
                        "currentPage": tab.current_page, "totalPages": tab.total_pages});
                    if id == "bookmarks.preview_tree"
                        || writes
                            && (matches!(
                                id.as_str(),
                                "bookmarks.apply_plan"
                                    | "bookmarks.delete_batch"
                                    | "bookmarks.set_style"
                            ) || (id == "bookmarks.update" && input.get("items").is_some()))
                    {
                        use crate::assistant::mcp::bookmarks::{Outline, plan, write};
                        let mut items = self.bookmarks.lock().unwrap();
                        let outline = Outline {
                            items: &items,
                            total: tab.total_pages.unwrap(),
                            dirty: tab.dirty,
                            untitled: "Untitled",
                        };
                        let args = input.as_object().unwrap();
                        if writes {
                            let edit = write(&outline, &id, args)?;
                            result.as_object_mut().unwrap().extend(edit.extra);
                            if let Some(next) = edit.next {
                                *items = next;
                            }
                        } else {
                            result
                                .as_object_mut()
                                .unwrap()
                                .extend(plan(&outline, args, &id)?.1.as_object().unwrap().clone());
                        }
                    }
                    if writes {
                        let next = format!("{}+{id}", tab.content.clone().unwrap_or_default());
                        tab.content = Some(next);
                        tab.dirty = true;
                    }
                    if dry_run {
                        result["dryRun"] = true.into();
                        result["wouldRun"] = true.into();
                    }
                    Outcome {
                        result,
                        successor: writes.then(|| tab.guard()),
                    }
                }
            };
            self.applied.lock().unwrap().push(applied);
            Ok(outcome)
        }

        fn needs_ocr(&self, _: &TabView, _: &Cancel) -> Result<bool, String> {
            Err("OCR preflight unavailable".into())
        }

        fn read_pages(
            &self,
            tab: &TabView,
            pages: &[u64],
            _: &Cancel,
        ) -> Result<Vec<PageTextRead>, String> {
            let overrides = self.page_texts.lock().unwrap();
            let unavailable = self.unavailable_pages.lock().unwrap();
            let incomplete = self.incomplete_pages.lock().unwrap();
            let result = pages
                .iter()
                .map(|&p| {
                    if unavailable.contains(&p) {
                        return PageTextRead {
                            page: p,
                            text: String::new(),
                            text_unavailable: true,
                            incomplete_text: false,
                        };
                    }
                    let text = overrides.get(&p).cloned().unwrap_or_else(|| {
                        format!(
                            "{} page {p} at {}",
                            tab.tab_id,
                            tab.content.clone().unwrap_or_default()
                        )
                    });
                    PageTextRead {
                        page: p,
                        text,
                        text_unavailable: false,
                        incomplete_text: incomplete.contains(&p),
                    }
                })
                .collect();
            if let Some(user) = self.after_page_read.lock().unwrap().take() {
                user(&mut self.view.lock().unwrap());
            }
            Ok(result)
        }

        fn read_page_data(&self, _: &TabView, page: u64, _: &Cancel) -> Result<Value, String> {
            if let Some(user) = self.after_page_read.lock().unwrap().take() {
                user(&mut self.view.lock().unwrap());
            }
            self.page_data
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| format!("Page {page} has no readable text."))
        }

        fn search(
            &self,
            tab: &TabView,
            query: crate::search::Query,
            pages: Option<&[u32]>,
            range: std::ops::Range<usize>,
            cancel: &Cancel,
        ) -> Result<SearchWindow, String> {
            if cancel.is_cancelled() {
                return Err("MCP request cancelled.".into());
            }
            if let Some(hits) = self.indexed_hits.lock().unwrap().as_ref() {
                return Ok(SearchWindow {
                    results: hits.iter().skip(range.start).cloned().collect(),
                    total_available: hits.len(),
                    truncated: false,
                    coverage: None,
                });
            }
            let total_pages = tab.total_pages.unwrap_or(0) as u32;
            let scope: Vec<u32> = match pages {
                Some(list) if !list.is_empty() => list.to_vec(),
                _ => (1..=total_pages).collect(),
            };
            let pattern = if query.use_regex {
                query.text.clone()
            } else {
                regex::escape(&query.text)
            };
            let pattern = if query.whole_word {
                format!(r"\b(?:{pattern})\b")
            } else {
                pattern
            };
            let re = regex::RegexBuilder::new(&pattern)
                .case_insensitive(!query.match_case)
                .build()
                .map_err(|e| e.to_string())?;
            let overrides = self.page_texts.lock().unwrap();
            let unavailable = self.unavailable_pages.lock().unwrap();
            let incomplete = self.incomplete_pages.lock().unwrap();
            let mut results = Vec::new();
            let mut match_index = 0usize;
            for page in scope {
                if unavailable.contains(&u64::from(page)) {
                    continue;
                }
                let text = overrides.get(&u64::from(page)).cloned().unwrap_or_else(|| {
                    format!(
                        "{} page {page} at {}",
                        tab.tab_id,
                        tab.content.clone().unwrap_or_default()
                    )
                });
                for (page_match_index, m) in re.find_iter(&text).enumerate() {
                    let start_offset = text[..m.start()].encode_utf16().count();
                    let end_offset = text[..m.end()].encode_utf16().count();
                    let before_start = text[..m.start()]
                        .char_indices()
                        .rev()
                        .nth(55)
                        .map_or(0, |(i, _)| i);
                    let after_end = text[m.end()..]
                        .char_indices()
                        .nth(56)
                        .map_or(text.len(), |(i, _)| m.end() + i);
                    results.push(crate::search::Hit {
                        page_number: page,
                        page_match_index,
                        match_index,
                        start_offset,
                        end_offset,
                        excerpt: crate::search::Excerpt {
                            prefix: before_start > 0,
                            suffix: after_end < text.len(),
                            before: text[before_start..m.start()].to_owned(),
                            matched: m.as_str().to_owned(),
                            after: text[m.end()..after_end].to_owned(),
                        },
                    });
                    match_index += 1;
                }
            }
            let mut pages_written = 0u32;
            let mut missing_text_page_sample = Vec::new();
            for page in 1..=total_pages {
                let p64 = u64::from(page);
                let has_text = !unavailable.contains(&p64)
                    && !overrides
                        .get(&p64)
                        .is_some_and(|text| text.trim().is_empty());
                if has_text {
                    pages_written += 1;
                } else if missing_text_page_sample.len() < 80 {
                    missing_text_page_sample.push(page);
                }
            }
            let incomplete_text = (1..=total_pages)
                .any(|p| unavailable.contains(&u64::from(p)) || incomplete.contains(&u64::from(p)));
            Ok(SearchWindow {
                results: results.into_iter().skip(range.start).collect(),
                total_available: match_index,
                truncated: false,
                coverage: Some(crate::search::Coverage {
                    page_count: total_pages,
                    pages_scanned: total_pages,
                    pages_written,
                    truncated: false,
                    incomplete_text,
                    missing_text_page_sample,
                    wordless: pages_written == 0 && !incomplete_text,
                }),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn iso_timestamps_match_javascript() {
        assert_eq!(super::iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(super::iso(1_766_188_800_123), "2025-12-20T00:00:00.123Z");
        assert_eq!(super::iso(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }
}
