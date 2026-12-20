//! The Bookmarks tab of the sidebar (M18, section 9.2 "Bookmarks"), after `PdfOutline.vue`: the
//! document's outline as the history holds it, one row per visible entry. A row takes the view to its
//! page; the panel creates, renames, removes, moves and nests entries, each one undoable metadata edit
//! of the shared document, so a linked view shows it at once (ED09).
//!
//! Keyboard reach: Up and Down walk the rows, Enter goes to the page, Right and Left expand and collapse,
//! F2 renames, Delete removes, Insert adds an entry for the current page after the selected one, Alt+Up
//! and Alt+Down move it among its siblings, Alt+Right nests it under the one before, Alt+Left takes it
//! out a level. An entry is the catalog's own record, so its destination, action and name stay as they
//! were unless the reader changes them; a selected thumbnail never retargets one.
//!
//! D28: no drag and drop, no bold, italic or colour controls (an entry keeps its own), no multiple
//! selection; the same moves are on the keyboard and the buttons.
use super::Viewer;
use crate::{
    field::{self, Field},
    shell::{settings::Settings, theme::Theme},
};
use gpui::{
    AnyElement, ClickEvent, Context, Focusable, KeyDownEvent, MouseButton, MouseDownEvent, Role,
    SharedString, Window, div, prelude::*, px,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// A path of child indexes from the top level to one entry.
pub(super) type Path = Vec<usize>;

/// The panel's own state, kept with the tab's sidebar.
#[derive(Default)]
pub(super) struct Outline {
    pub selected: Option<Path>,
    pub collapsed: BTreeSet<Path>,
    pub rename: Option<(Path, gpui::Entity<Field>)>,
}

/// One visible row.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    path: Path,
    depth: usize,
    title: String,
    page: Option<u64>,
    children: bool,
}

fn children(items: &[Value], path: &[usize]) -> Option<Vec<Value>> {
    let mut level = items.to_vec();
    for &index in path {
        level = level.get(index)?["items"].as_array()?.clone();
    }
    Some(level)
}

fn entry_mut<'a>(items: &'a mut [Value], path: &[usize]) -> Option<&'a mut Value> {
    let (&first, rest) = path.split_first()?;
    let mut entry = items.get_mut(first)?;
    for &index in rest {
        entry = entry["items"].as_array_mut()?.get_mut(index)?;
    }
    Some(entry)
}

/// The list holding the entry at `path`: the top level or a parent's `items`.
fn siblings_mut<'a>(items: &'a mut Vec<Value>, path: &[usize]) -> Option<&'a mut Vec<Value>> {
    match path.split_last()?.1 {
        [] => Some(items),
        parent => entry_mut(items, parent)?["items"].as_array_mut(),
    }
}

/// The visible rows of `items`: an entry's children show unless it is collapsed.
fn rows(items: &[Value], collapsed: &BTreeSet<Path>) -> Vec<Row> {
    fn walk(items: &[Value], prefix: &mut Path, collapsed: &BTreeSet<Path>, out: &mut Vec<Row>) {
        for (index, item) in items.iter().enumerate() {
            prefix.push(index);
            let kids = item["items"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            out.push(Row {
                path: prefix.clone(),
                depth: prefix.len() - 1,
                title: item["title"].as_str().unwrap_or_default().to_owned(),
                page: item["pageIndex"].as_u64(),
                children: !kids.is_empty(),
            });
            if !collapsed.contains(prefix) {
                walk(kids, prefix, collapsed, out);
            }
            prefix.pop();
        }
    }
    let mut out = Vec::new();
    walk(items, &mut Vec::new(), collapsed, &mut out);
    out
}

/// A new entry for zero-based `page`, as the predecessor's outline adds one.
fn new_entry(title: &str, page: u32) -> Value {
    json!({"title": title, "pageIndex": page, "namedDest": null, "bold": false, "italic": false,
        "color": null, "items": []})
}

/// The outline edits. Each returns the path of the entry it leaves selected, or `None` when it cannot
/// apply (the tree is unchanged then).
pub(super) mod edit {
    use super::*;

    /// Adds `entry` after `after`, or at the end of the top level.
    pub fn add(items: &mut Vec<Value>, after: Option<&[usize]>, entry: Value) -> Option<Path> {
        match after {
            Some(path) => {
                let index = *path.last()? + 1;
                siblings_mut(items, path)?.insert(index, entry);
                let mut added = path.to_vec();
                *added.last_mut()? = index;
                Some(added)
            }
            None => {
                items.push(entry);
                Some(vec![items.len() - 1])
            }
        }
    }

    pub fn rename(items: &mut [Value], path: &[usize], title: &str) -> Option<Path> {
        let entry = entry_mut(items, path)?;
        if entry["title"] == title {
            return None;
        }
        entry["title"] = title.into();
        // The source spelling of a renamed entry no longer applies.
        if let Value::Object(entry) = entry {
            entry.remove("originalNamedDest");
        }
        Some(path.to_vec())
    }

    /// Removes the entry and its children; the selection goes to the entry after it, else before.
    pub fn remove(items: &mut Vec<Value>, path: &[usize]) -> Option<Path> {
        let index = *path.last()?;
        let siblings = siblings_mut(items, path)?;
        if index >= siblings.len() {
            return None;
        }
        siblings.remove(index);
        let mut next = path.to_vec();
        if siblings.is_empty() {
            next.pop();
            return Some(next);
        }
        *next.last_mut()? = index.min(siblings.len() - 1);
        Some(next)
    }

    /// Moves the entry one place among its siblings.
    pub fn shift(items: &mut Vec<Value>, path: &[usize], down: bool) -> Option<Path> {
        let index = *path.last()?;
        let siblings = siblings_mut(items, path)?;
        let other = if down {
            index + 1
        } else {
            index.checked_sub(1)?
        };
        if other >= siblings.len() {
            return None;
        }
        siblings.swap(index, other);
        let mut moved = path.to_vec();
        *moved.last_mut()? = other;
        Some(moved)
    }

    /// Nests the entry as the last child of the sibling before it.
    pub fn indent(items: &mut Vec<Value>, path: &[usize]) -> Option<Path> {
        let index = *path.last()?;
        let before = index.checked_sub(1)?;
        let siblings = siblings_mut(items, path)?;
        let entry = siblings.remove(index);
        let target = siblings[before]["items"].as_array_mut();
        let Some(target) = target else {
            siblings.insert(index, entry);
            return None;
        };
        target.push(entry);
        let mut nested = path.to_vec();
        *nested.last_mut()? = before;
        nested.push(target.len() - 1);
        Some(nested)
    }

    /// Takes the entry out of its parent, right after it.
    pub fn outdent(items: &mut Vec<Value>, path: &[usize]) -> Option<Path> {
        if path.len() < 2 {
            return None;
        }
        let parent = &path[..path.len() - 1];
        let entry = siblings_mut(items, path)?.remove(*path.last()?);
        let parent_index = *parent.last()?;
        siblings_mut(items, parent)?.insert(parent_index + 1, entry);
        let mut out = parent.to_vec();
        *out.last_mut()? = parent_index + 1;
        Some(out)
    }
}

fn text(cx: &gpui::App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

impl Viewer {
    fn outline_items(&self) -> Option<Vec<Value>> {
        self.document
            .as_ref()?
            .edits
            .as_ref()?
            .metadata()
            .bookmarks
            .clone()
    }

    fn outline(&mut self) -> Option<&mut Outline> {
        self.tab
            .sidebar
            .as_mut()
            .map(|sidebar| &mut sidebar.outline)
    }

    /// Applies one outline edit as an undoable metadata change of the shared document.
    fn edit_outline(
        &mut self,
        name: &'static str,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Vec<Value>) -> Option<Path>,
    ) {
        if self.editor.blocked() {
            return;
        }
        let Some((_, mut edits)) = self.edit_snapshot() else {
            return;
        };
        let mut next = edits.metadata().clone();
        let Some(items) = next.bookmarks.as_mut() else {
            self.editor.feedback_key("bookmarks.unavailable");
            cx.notify();
            return;
        };
        let Some(selected) = change(items) else {
            return;
        };
        match edits.set_metadata(next) {
            Ok(true) => {
                self.commit_edits(edits, cx);
                if let Some(outline) = self.outline() {
                    outline.selected = Some(selected);
                    // Paths shift with an edit: what was collapsed opens again.
                    outline.collapsed.clear();
                }
                self.record(json!({"event": "bookmarks-edited", "edit": name}));
            }
            Ok(false) => {}
            Err(error) => self.editor.feedback(error.message),
        }
        cx.notify();
    }

    fn selected_bookmark(&self) -> Option<Path> {
        self.tab.sidebar.as_ref()?.outline.selected.clone()
    }

    /// Makes zero-based `page` the one the document opens on (`None`: the default, page 1).
    pub(super) fn set_opening_page(&mut self, page: Option<u32>, cx: &mut Context<Self>) {
        let Some((_, mut edits)) = self.edit_snapshot() else {
            return;
        };
        let mut next = edits.metadata().clone();
        if next.opening.is_none() {
            return;
        }
        next.opening = Some(crate::history::metadata::Opening(
            page.filter(|page| *page > 0),
        ));
        if let Ok(true) = edits.set_metadata(next) {
            self.commit_edits(edits, cx);
            self.record(json!({"event": "opening-page-set", "page": page.map(|page| page + 1)}));
        }
        cx.notify();
    }

    pub(super) fn add_bookmark(&mut self, cx: &mut Context<Self>) {
        let page = self.page.saturating_sub(1) as u32;
        let title = text(cx, "bookmarks.newBookmark");
        let after = self.selected_bookmark();
        self.edit_outline("add", cx, |items| {
            edit::add(items, after.as_deref(), new_entry(&title, page))
        });
    }

    fn remove_bookmark(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.selected_bookmark() {
            self.edit_outline("remove", cx, |items| edit::remove(items, &path));
        }
    }

    fn move_bookmark(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(path) = self.selected_bookmark() else {
            return;
        };
        let name = match key {
            "up" | "down" => "move",
            "right" => "indent",
            _ => "outdent",
        };
        let key = key.to_owned();
        self.edit_outline(name, cx, |items| match key.as_str() {
            "up" => edit::shift(items, &path, false),
            "down" => edit::shift(items, &path, true),
            "right" => edit::indent(items, &path),
            _ => edit::outdent(items, &path),
        });
    }

    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(path), Some(items)) = (self.selected_bookmark(), self.outline_items()) else {
            return;
        };
        let Some(title) = children(&items, &path[..path.len() - 1]).and_then(|level| {
            level.get(*path.last()?)?["title"]
                .as_str()
                .map(str::to_owned)
        }) else {
            return;
        };
        let field = cx.new(|cx| Field::sidebar(&title, cx));
        window.focus(&field.focus_handle(cx), cx);
        if let Some(outline) = self.outline() {
            outline.rename = Some((path, field));
        }
        cx.notify();
    }

    fn finish_rename(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, field)) = self.outline().and_then(|outline| outline.rename.take()) else {
            return;
        };
        let title = field.read(cx).text().trim().to_owned();
        if let Some(sidebar) = &self.tab.sidebar {
            window.focus(&sidebar.focuses.outline, cx);
        }
        if commit && !title.is_empty() {
            self.edit_outline("rename", cx, |items| edit::rename(items, &path, &title));
        }
        cx.notify();
    }

    fn go_to_bookmark(&mut self, row: &Row, cx: &mut Context<Self>) {
        if let Some(page) = row.page {
            self.sidebar_jump(page as usize + 1, cx);
            self.record(json!({"event": "bookmark-followed", "page": page + 1}));
        }
    }

    fn outline_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .tab
            .sidebar
            .as_ref()
            .is_some_and(|s| s.outline.rename.is_some())
        {
            return;
        }
        let Some(items) = self.outline_items() else {
            return;
        };
        let collapsed = self
            .tab
            .sidebar
            .as_ref()
            .map(|s| s.outline.collapsed.clone())
            .unwrap_or_default();
        let shown = rows(&items, &collapsed);
        let m = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let current = self
            .selected_bookmark()
            .and_then(|path| shown.iter().position(|row| row.path == path));
        let select = |viewer: &mut Self, index: usize| {
            if let Some(outline) = viewer.outline() {
                outline.selected = shown.get(index).map(|row| row.path.clone());
            }
            viewer.rested = false;
        };
        match key {
            "up" | "down" | "left" | "right" if m.alt && !m.control && !m.platform => {
                self.move_bookmark(key, cx)
            }
            "down" if !m.modified() => select(
                self,
                current.map_or(0, |i| (i + 1).min(shown.len().saturating_sub(1))),
            ),
            "up" if !m.modified() => select(self, current.map_or(0, |i| i.saturating_sub(1))),
            "home" if !m.modified() => select(self, 0),
            "end" if !m.modified() => select(self, shown.len().saturating_sub(1)),
            "right" | "left" if !m.modified() => {
                if let Some(row) = current
                    .and_then(|i| shown.get(i))
                    .filter(|row| row.children)
                    && let Some(outline) = self.outline()
                {
                    if key == "left" {
                        outline.collapsed.insert(row.path.clone());
                    } else {
                        outline.collapsed.remove(&row.path);
                    }
                }
            }
            "enter" if !m.modified() => {
                if let Some(row) = current.and_then(|i| shown.get(i)).cloned() {
                    self.go_to_bookmark(&row, cx);
                }
            }
            "f2" if !m.modified() => self.start_rename(window, cx),
            "delete" if !m.modified() => self.remove_bookmark(cx),
            "insert" if !m.modified() => self.add_bookmark(cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The Bookmarks tab's body.
    pub(super) fn bookmarks_element(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let strings = active.strings.clone();
        let editable = self.editable();
        let Some(sidebar) = self.tab.sidebar.as_ref() else {
            return div().into_any_element();
        };
        let focus = sidebar.focuses.outline.clone();
        let selected = sidebar.outline.selected.clone();
        let rename = sidebar.outline.rename.clone();
        let collapsed = sidebar.outline.collapsed.clone();
        let button = |id: &'static str, key: &'static str, enabled: bool| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(strings.text(key).to_owned())
                .px_2()
                .py_1()
                .rounded_md()
                .text_sm()
                .border_1()
                .border_color(theme.border)
                .when(!enabled, |b| b.opacity(0.45))
                .when(enabled, |b| {
                    b.cursor_pointer().hover(move |s| s.bg(theme.selected))
                })
                .child(strings.text(key).to_owned())
        };
        let has_selection = selected.is_some();
        let controls = div()
            .id("bookmark-controls")
            .role(Role::Toolbar)
            .aria_label(strings.text("bookmarks.controls").to_owned())
            .flex()
            .flex_wrap()
            .gap_1()
            .child(
                button("bookmark-add", "bookmarks.addTopLevel", editable)
                    .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| viewer.add_bookmark(cx))),
            )
            .child(
                button(
                    "bookmark-rename",
                    "bookmarks.editBookmark",
                    editable && has_selection,
                )
                .on_click(
                    cx.listener(|viewer, _: &ClickEvent, window, cx| {
                        viewer.start_rename(window, cx)
                    }),
                ),
            )
            .child(
                button(
                    "bookmark-remove",
                    "bookmarks.removeBookmark",
                    editable && has_selection,
                )
                .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| viewer.remove_bookmark(cx))),
            );
        let Some(items) = self.outline_items() else {
            let message = if self
                .document
                .as_ref()
                .and_then(|d| d.edits.as_ref())
                .is_some_and(|e| e.ready())
            {
                "bookmarks.unavailable"
            } else {
                "bookmarks.loading"
            };
            return div()
                .id("bookmarks-empty")
                .role(Role::Status)
                .text_sm()
                .text_color(theme.muted)
                .child(strings.text(message).to_owned())
                .into_any_element();
        };
        let shown = rows(&items, &collapsed);
        let mut list = div()
            .id("bookmarks")
            .role(Role::Tree)
            .aria_label(strings.text("sidebar.bookmarks").to_owned())
            .track_focus(&focus)
            .on_key_down(cx.listener(Self::outline_key))
            .on_action(cx.listener(|viewer, _: &field::CommitSearch, window, cx| {
                if viewer
                    .tab
                    .sidebar
                    .as_ref()
                    .is_some_and(|s| s.outline.rename.is_some())
                {
                    viewer.finish_rename(true, window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                if viewer
                    .tab
                    .sidebar
                    .as_ref()
                    .is_some_and(|s| s.outline.rename.is_some())
                {
                    viewer.finish_rename(false, window, cx);
                    cx.stop_propagation();
                }
            }))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        if shown.is_empty() {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(theme.muted)
                    .child(strings.text("bookmarks.noBookmarks").to_owned()),
            );
        }
        for (index, row) in shown.into_iter().enumerate() {
            let on = selected.as_ref() == Some(&row.path);
            let renaming = rename
                .as_ref()
                .filter(|(path, _)| *path == row.path)
                .map(|(_, field)| field.clone());
            let label = match row.page {
                Some(page) => format!("{} · {}", row.title, page + 1),
                None => row.title.clone(),
            };
            let clicked = row.clone();
            let entry = div()
                .id(("bookmark", index))
                .role(Role::TreeItem)
                .aria_label(SharedString::from(label.clone()))
                .aria_selected(on)
                .when(row.children, |d| {
                    d.aria_expanded(!collapsed.contains(&row.path))
                })
                .when(on, |d| d.bg(theme.selected).aria_active_descendant())
                .flex()
                .items_center()
                .gap_1()
                .pl(px(4. + 14. * row.depth as f32))
                .pr_1()
                .py_1()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .hover(move |s| s.bg(theme.selected))
                .on_mouse_down(MouseButton::Left, {
                    let focus = focus.clone();
                    move |_: &MouseDownEvent, window, cx| window.focus(&focus, cx)
                })
                .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                    if let Some(outline) = viewer.outline() {
                        outline.selected = Some(clicked.path.clone());
                    }
                    viewer.go_to_bookmark(&clicked, cx);
                    cx.notify();
                }))
                .child(if row.children {
                    if collapsed.contains(&row.path) {
                        "▸"
                    } else {
                        "▾"
                    }
                } else {
                    " "
                });
            list = list.child(match renaming {
                Some(field) => entry.child(field).into_any_element(),
                None => entry
                    .child(div().flex_1().min_w_0().truncate().child(row.title))
                    .child(
                        div()
                            .text_color(theme.muted)
                            .child(row.page.map(|p| (p + 1).to_string()).unwrap_or_default()),
                    )
                    .into_any_element(),
            });
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .flex_1()
            .min_h_0()
            .child(controls)
            .child(list)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Vec<Value> {
        vec![
            json!({"title": "One", "pageIndex": 0, "items": [
                {"title": "One.a", "pageIndex": 1, "items": []}]}),
            json!({"title": "Two", "pageIndex": 2, "items": []}),
        ]
    }

    fn titles(items: &[Value]) -> Vec<(usize, String)> {
        rows(items, &BTreeSet::new())
            .into_iter()
            .map(|row| (row.depth, row.title))
            .collect()
    }

    #[test]
    fn rows_follow_the_tree_and_collapse() {
        let items = tree();
        assert_eq!(
            titles(&items),
            [(0, "One".into()), (1, "One.a".into()), (0, "Two".into())]
        );
        let collapsed = BTreeSet::from([vec![0]]);
        assert_eq!(rows(&items, &collapsed).len(), 2);
    }

    #[test]
    fn edits_add_rename_move_nest_and_remove() {
        let mut items = tree();
        assert_eq!(
            edit::add(&mut items, Some(&[0, 0]), new_entry("New", 4)),
            Some(vec![0, 1])
        );
        assert_eq!(
            edit::rename(&mut items, &[0, 1], "Renamed"),
            Some(vec![0, 1])
        );
        assert_eq!(
            edit::rename(&mut items, &[0, 1], "Renamed"),
            None,
            "no change"
        );
        assert_eq!(edit::shift(&mut items, &[0, 1], false), Some(vec![0, 0]));
        assert_eq!(
            edit::shift(&mut items, &[0, 0], false),
            None,
            "already first"
        );
        assert_eq!(edit::outdent(&mut items, &[0, 0]), Some(vec![1]));
        assert_eq!(
            titles(&items),
            [
                (0, "One".into()),
                (1, "One.a".into()),
                (0, "Renamed".into()),
                (0, "Two".into())
            ]
        );
        assert_eq!(edit::indent(&mut items, &[2]), Some(vec![1, 0]));
        assert_eq!(edit::indent(&mut items, &[0]), None, "nothing before it");
        assert_eq!(edit::remove(&mut items, &[1, 0]), Some(vec![1]));
        assert_eq!(
            titles(&items),
            [
                (0, "One".into()),
                (1, "One.a".into()),
                (0, "Renamed".into())
            ]
        );
        assert_eq!(
            edit::add(&mut items, None, new_entry("Last", 0)),
            Some(vec![2])
        );
    }
}
