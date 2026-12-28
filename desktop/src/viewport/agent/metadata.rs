//! Bookmarks, page labels and the opening page (`createDocumentAgentBookmarks.ts`,
//! `createDocumentAgentPageLabels.ts`): read from the document's metadata and changed as one undoable
//! metadata edit of the shared document, exactly as the Bookmarks panel and the numbering dialog do.
use super::Viewer;
use crate::{
    assistant::mcp::bookmarks::{self, Outline},
    history::metadata::{Metadata, Opening},
    page_labels::plan::{self, Labels},
    shell::settings::Settings,
};
use gpui::{App, Context};
use serde_json::{Map, Value, json};

/// `parseAgentOpeningPageSetInput`: the one-based page, `None` for the default page 1.
pub(super) fn opening_input(
    input: &Map<String, Value>,
    id: &str,
    total: u32,
) -> Result<Option<u32>, String> {
    let raw = input.get("page").or_else(|| input.get("pageNumber"));
    let Some(raw) = raw else {
        return Err(format!(
            "{id} requires page (one-based page number, or 1 / null to reset to default page 1)."
        ));
    };
    if raw.is_null() {
        return Ok(None);
    }
    let page = raw
        .as_f64()
        .filter(|p| p.fract() == 0.0 && *p >= 1.0 && *p <= 9_007_199_254_740_991.0)
        .ok_or_else(|| format!("{id} page must be a positive integer or null."))?;
    if total > 0 && page > f64::from(total) {
        return Err(format!("{id} page {} is outside 1..{total}.", page as u64));
    }
    Ok((page as u32 > 1).then_some(page as u32))
}

impl Viewer {
    fn agent_metadata(&self) -> Result<&Metadata, String> {
        self.document
            .as_ref()
            .and_then(|doc| doc.edits.as_ref())
            .map(|edits| edits.metadata())
            .ok_or_else(|| {
                format!(
                    "Tab {} does not have an editable document yet.",
                    self.tab.id
                )
            })
    }

    /// Makes `next` the document's metadata as one undoable edit, as the outline panel does.
    fn agent_set_metadata(
        &mut self,
        name: &'static str,
        next: Metadata,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        let (_, mut edits) = self.edit_snapshot().ok_or_else(|| {
            format!(
                "Tab {} does not have an editable document yet.",
                self.tab.id
            )
        })?;
        let changed = edits.set_metadata(next).map_err(|error| error.message)?;
        if changed {
            if !self.commit_edits(edits, cx) {
                return Err(if crate::application::update::sealed(cx) {
                    "EVB Viewer is restarting to install an update. Nothing was changed.".into()
                } else {
                    "The edit could not be applied right now.".into()
                });
            }
            if let Some(sidebar) = self.tab.sidebar.as_mut() {
                // Paths shift with an edit: no opened branch stays. The selection follows
                // its bookmarks when the panel next reads the outline.
                sidebar.outline.forget_opened();
            }
            self.record(json!({"event": "agent-metadata-edited", "edit": name}));
        }
        cx.notify();
        Ok(changed)
    }

    fn agent_outline_items(&self) -> Result<Vec<Value>, String> {
        self.agent_metadata()?
            .bookmarks
            .clone()
            .ok_or_else(|| format!("The bookmarks of tab {} could not be read.", self.tab.id))
    }

    fn agent_bookmarks_dirty(&self) -> bool {
        self.document
            .as_ref()
            .and_then(|doc| doc.edits.as_ref())
            .is_some_and(|edits| edits.bookmarks_dirty())
    }

    fn agent_untitled(cx: &App) -> String {
        cx.global::<Settings>()
            .active
            .strings
            .text("bookmarks.untitled")
            .to_owned()
    }

    pub(super) fn agent_bookmarks(
        &mut self,
        id: &str,
        input: &Map<String, Value>,
        dry_run: bool,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let items = self.agent_outline_items()?;
        let untitled = Self::agent_untitled(cx);
        let outline = Outline {
            items: &items,
            total: self.pages().len() as u64,
            dirty: self.agent_bookmarks_dirty(),
            untitled: &untitled,
        };
        match id {
            "bookmarks.read" | "toc.read" => {
                // The `bookmarks` and `toc` resources: the tree under the field the request named.
                let field = if id == "toc.read" { "toc" } else { "bookmarks" };
                let mut snapshot = bookmarks::read(&outline);
                let tree = snapshot.remove("bookmarks").unwrap_or_default();
                let uri = input.get("uri").and_then(Value::as_str).map_or_else(
                    || format!("evb://document/{}/{field}", self.tab.id),
                    str::to_owned,
                );
                let mut out = Map::new();
                out.insert("uri".into(), uri.into());
                out.insert("tabId".into(), self.tab.id.clone().into());
                out.insert("status".into(), "ready".into());
                out.insert("schemaVersion".into(), 2.into());
                out.insert("treeField".into(), field.into());
                out.extend(snapshot);
                out.insert(field.into(), tree);
                Ok(Value::Object(out))
            }
            "bookmarks.preview_tree" => {
                let (_, plan) = bookmarks::plan(&outline, input, id)?;
                Ok(plan)
            }
            _ => {
                let write = bookmarks::write(&outline, id, input)?;
                if dry_run {
                    return Ok(Value::Null);
                }
                let mut answer = match write.next {
                    Some(next) => {
                        let mut metadata = self.agent_metadata()?.clone();
                        metadata.bookmarks = Some(next);
                        self.agent_set_metadata("bookmarks", metadata, cx)?;
                        let items = self.agent_outline_items()?;
                        bookmarks::read(&Outline {
                            items: &items,
                            dirty: self.agent_bookmarks_dirty(),
                            ..outline
                        })
                    }
                    None => bookmarks::read(&outline),
                };
                answer.extend(write.extra);
                Ok(Value::Object(answer))
            }
        }
    }

    fn agent_label_state(
        &self,
    ) -> Result<(Vec<crate::history::metadata::LabelRange>, bool), String> {
        let ranges = self
            .agent_metadata()?
            .labels
            .clone()
            .ok_or_else(|| format!("Page labels are not ready for tab {}.", self.tab.id))?;
        let dirty = self
            .document
            .as_ref()
            .and_then(|doc| doc.edits.as_ref())
            .is_some_and(|edits| edits.labels_dirty());
        Ok((ranges, dirty))
    }

    pub(super) fn agent_labels(
        &self,
        id: &str,
        input: &Map<String, Value>,
        cx: &App,
    ) -> Result<Value, String> {
        let _ = cx;
        let (ranges, dirty) = self.agent_label_state()?;
        let total = self.pages().len() as u32;
        match id {
            "page_labels.read" => Ok(plan::read(&ranges, total, dirty)),
            "page_labels.preview" => {
                let labels = Labels {
                    ranges: &ranges,
                    total,
                    dirty,
                };
                plan::preview(&labels, input, id).map(|(_, plan)| plan)
            }
            _ => Err(format!("Unsupported EVB agent action: {id}")),
        }
    }

    pub(super) fn agent_label_write(
        &mut self,
        id: &str,
        input: &Map<String, Value>,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let (ranges, dirty) = self.agent_label_state()?;
        let total = self.pages().len() as u32;
        let labels = Labels {
            ranges: &ranges,
            total,
            dirty,
        };
        let (next, extra) = plan::write(&labels, id, input)?;
        let mut metadata = self.agent_metadata()?.clone();
        metadata.labels = Some(next);
        self.agent_set_metadata("page-labels", metadata, cx)?;
        let (ranges, dirty) = self.agent_label_state()?;
        let mut answer = plan::read(&ranges, total, dirty);
        if let Some(answer) = answer.as_object_mut() {
            answer.extend(extra);
        }
        Ok(answer)
    }

    /// `createAgentOpeningPageSnapshot`.
    fn agent_opening_snapshot(&self) -> Result<Value, String> {
        let opening = self
            .agent_metadata()?
            .opening
            .ok_or_else(|| format!("The opening page of tab {} could not be read.", self.tab.id))?;
        let total = self.pages().len() as u32;
        let explicit = opening.0.map(|page| page + 1);
        let effective = (total > 0).then(|| explicit.unwrap_or(1));
        let label = effective.map(|page| {
            let labels = self.document.as_ref().map(|doc| &doc.labels);
            match labels.and_then(|l| l.label(page as usize)) {
                Some(logical) if logical != page.to_string() => format!("{logical} ({page})"),
                _ => page.to_string(),
            }
        });
        let dirty = self
            .document
            .as_ref()
            .and_then(|doc| doc.edits.as_ref())
            .is_some_and(|edits| edits.opening_dirty());
        Ok(
            json!({"schemaVersion": 1, "totalPages": total, "openingPage": explicit,
            "effectiveOpeningPage": effective, "isDefault": explicit.is_none(),
            "openingPageLabel": label, "dirty": dirty, "resolved": true}),
        )
    }

    pub(super) fn agent_opening(
        &mut self,
        id: &str,
        input: &Map<String, Value>,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        if id == "document.read_opening_page" {
            let mut out = Map::new();
            let uri = input.get("uri").and_then(Value::as_str).map_or_else(
                || format!("evb://document/{}/opening-page", self.tab.id),
                str::to_owned,
            );
            out.insert("uri".into(), uri.into());
            out.insert("tabId".into(), self.tab.id.clone().into());
            out.insert("status".into(), "ready".into());
            if let Value::Object(snapshot) = self.agent_opening_snapshot()? {
                out.extend(snapshot);
            }
            return Ok(Value::Object(out));
        }
        let djvu = matches!(
            self.document.as_ref().map(|d| &d.source),
            Some(super::super::Source::Djvu(..))
        );
        if djvu {
            return Ok(
                json!({"ok": false, "blocked": true, "reason": "djvu-opening-page-unsupported",
                "requiredAction": "page_ops.convert_to_pdf"}),
            );
        }
        let total = self.pages().len() as u32;
        let target = if id == "document.set_opening_page" {
            opening_input(input, id, total)?
        } else {
            None
        };
        let previous = self.agent_opening_snapshot()?;
        let mut metadata = self.agent_metadata()?.clone();
        metadata.opening = Some(Opening(target.map(|page| page - 1)));
        let changed = self.agent_set_metadata("opening-page", metadata, cx)?;
        let mut out = Map::new();
        out.insert("changed".into(), changed.into());
        out.insert(
            "previousOpeningPage".into(),
            previous["openingPage"].clone(),
        );
        out.insert(
            "previousEffectiveOpeningPage".into(),
            previous["effectiveOpeningPage"].clone(),
        );
        if let Value::Object(snapshot) = self.agent_opening_snapshot()? {
            out.extend(snapshot);
        }
        Ok(Value::Object(out))
    }
}

#[cfg(test)]
#[gpui::test]
fn style_preview_checks_the_same_bookmark_revision_without_editing(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("agent-style", cx);
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let items = vec![json!({"title":"Original","pageIndex":0,"items":[]})];
            let revision = bookmarks::revision(&items);
            let mut meta = viewer.agent_metadata().unwrap().clone();
            meta.bookmarks = Some(items.clone());
            viewer.agent_set_metadata("bookmarks", meta, cx).unwrap();
            let id = "bookmarks.set_style";
            for input in [
                json!({"path":[0],"bold":true}),
                json!({"path":[0],"bold":true,"revision":revision+1}),
            ] {
                for dry in [true, false] {
                    let result =
                        viewer.agent_action(id, input.as_object().unwrap(), dry, window, cx);
                    assert!(result.err().unwrap().contains("revision"));
                }
            }
            let input = json!({"path":[0],"bold":true,"revision":revision});
            let input = input.as_object().unwrap();
            viewer.agent_action(id, input, true, window, cx).unwrap();
            assert_eq!(viewer.agent_outline_items().unwrap(), items);
            viewer.agent_action(id, input, false, window, cx).unwrap();
            assert_eq!(viewer.agent_outline_items().unwrap()[0]["bold"], true);
        });
    });
    std::fs::remove_dir_all(dir).unwrap();
}
