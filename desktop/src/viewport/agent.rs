//! What EVB Assistant and external MCP clients may read and do in one tab
//! view (M23). Kept apart from the viewport's own code: these only read its
//! state or call its existing commands.
use super::{PilotEdit, Status, Viewer};
use gpui::{App, Context};
use std::path::PathBuf;

/// One tab as the agent layer sees it.
pub struct AgentTab {
    pub file_name: Option<String>,
    pub path: Option<PathBuf>,
    pub djvu: bool,
    pub opening: bool,
    pub failed: bool,
    pub dirty: bool,
    pub saving: bool,
    pub current_page: Option<u64>,
    pub page_count: Option<u64>,
    pub page_labels: Option<crate::page_labels::PageLabels>,
    /// The shared document's key: a replaced document has another.
    pub instance: Option<u64>,
    /// Changes with every edit, undo, Save or reopen of the document.
    pub revision: Option<String>,
    /// The bytes this view reads, and the engine revision they have.
    pub read: Option<(PathBuf, String)>,
}

impl Viewer {
    pub fn agent_tab(&self, cx: &App) -> AgentTab {
        let shared = self.shared().map(|s| s.read(cx));
        let document = self.document.as_ref();
        let generation = document
            .and_then(|d| d.edits.as_ref())
            .map_or(0, |e| e.generation());
        let path = shared.map(|s| s.destination());
        AgentTab {
            file_name: Some(self.title(cx)).filter(|t| !t.is_empty()),
            djvu: path.as_deref().is_some_and(crate::djvu::is_djvu),
            path,
            opening: matches!(self.status, Status::Opening),
            failed: matches!(self.status, Status::Failed(_)),
            dirty: self.unsaved(cx),
            saving: shared.is_some_and(|s| s.saving),
            current_page: document.map(|_| self.page as u64),
            page_count: document.map(|_| self.pages().len() as u64),
            page_labels: document.map(|d| {
                let dirty = d.edits.as_ref().is_some_and(PilotEdit::labels_dirty);
                d.labels.clone().with_dirty(dirty)
            }),
            instance: shared.map(|s| s.key),
            revision: document.map(|d| format!("{}#{generation}", d.revision)),
            read: document
                .zip(shared)
                .map(|(d, s)| (s.view_path(), d.revision.to_string())),
        }
    }

    /// Shows a one-based page; false when there is no document or no such page.
    pub fn agent_go_to_page(&mut self, page: u64, cx: &mut Context<Self>) -> bool {
        let count = self.pages().len() as u64;
        if self.document.is_none() || page == 0 || page > count {
            return false;
        }
        self.jump(page as usize);
        cx.notify();
        true
    }

    /// The Save command, as the toolbar runs it. Its outcome shows in
    /// `agent_tab`: `saving` while it runs, a new `revision` when it lands.
    pub fn agent_save(&mut self, cx: &mut Context<Self>) {
        self.save(cx);
    }
}
