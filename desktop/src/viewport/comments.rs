//! The annotations panel: the predecessor's comments list (`PdfAnnotationCommentsList.vue`) in the
//! sidebar's Annotations tab. One row per live annotation of the shared history, in page order: its kind
//! and page, its colour, its text, its author and the replies read from the file under it. A row takes the
//! view to its annotation and selects it. Double-clicking a note or label opens its editor. The
//! delete control removes the annotation as one undoable command. The
//! filter matches the text, the replies, the author, the kind and `p3` or `page 3`, as `matchesCommentQuery`.
//!
//! D28: the rows show no creation time, no shape style preview and no search-match marks; the list keeps no
//! scroll position across an edit.
use super::{Viewer, tab::Panel};
use crate::{
    field::Field,
    history::annotations::{Entity, Kind},
    pilot_edit::{InventoryOmission, kinds},
    shell::{
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, Focusable, ListAlignment, ListState, MouseButton,
    MouseDownEvent, Pixels, Role, canvas, div, list, prelude::*, px,
};
use serde_json::{Value, json};
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    rc::Rc,
};

/// One row of the panel, read from its annotation.
#[derive(Clone, Hash)]
struct Row {
    id: String,
    page: u32,
    kind: &'static str,
    color: Option<[u8; 3]>,
    text: String,
    author: String,
    replies: Vec<(String, String)>,
    deletable: bool,
}

impl Row {
    // Selection only changes the border. Keep it out of the list's layout key
    // so a press on a scrolled row doesn't jump back to the top.
    fn selected(&self, selection: Option<&str>) -> bool {
        selection == Some(self.id.as_str())
    }

    /// The card is one action. Its painted text and replies are not
    /// separate accessibility nodes, including the lines hidden by clamping.
    fn accessible_name(&self, heading: &str) -> String {
        let mut name = heading.to_owned();
        for part in [&self.text, &self.author]
            .into_iter()
            .chain(
                self.replies
                    .iter()
                    .flat_map(|(author, text)| [author, text]),
            )
            .filter(|part| !part.is_empty())
        {
            name.push_str(" · ");
            name.push_str(part);
        }
        name
    }
}

/// The catalogue key of an annotation's kind, as `annotationKindLabelFromSubtype`.
fn kind_label(entity: &Entity) -> &'static str {
    let field = |key: &str| entity.fields.get(key).and_then(Value::as_str);
    match entity.kind {
        Kind::TextMarkup => match field("subtype") {
            Some("Highlight") => "annotations.highlightLabel",
            Some("Underline") => "annotations.underlineLabel",
            Some("Squiggly") => "annotations.squiggleLabel",
            Some("StrikeOut") => "annotations.strikeOutLabel",
            _ => "annotations.annotationLabel",
        },
        Kind::Note => "annotations.popUpNoteLabel",
        Kind::TextBox => "annotations.inlineNoteLabel",
        Kind::PlacedImage => "annotations.imageLabel",
        Kind::Shape => match field("tool") {
            Some("draw") => "annotations.freehandLineLabel",
            Some("line") => "annotations.lineLabel",
            Some("arrow") => "annotations.arrowLabel",
            Some("rectangle") => "annotations.rectangleLabel",
            Some("circle") => "annotations.circleLabel",
            Some("polygon") => "annotations.polygonLabel",
            _ => "annotations.annotationLabel",
        },
    }
}

fn row(entity: &Entity) -> Row {
    let text = |key: &str| {
        entity
            .fields
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    // Replies live in the file under the saved object: an annotation without one (new, or brought back
    // after a saved deletion took its replies) has none.
    let replies = entity
        .fields
        .get("replies")
        .filter(|_| entity.identity.pdf_ref.is_some())
        .and_then(Value::as_array)
        .map(|replies| {
            replies
                .iter()
                .map(|reply| {
                    let part = |key: &str| {
                        reply
                            .get(key)
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .trim()
                            .to_owned()
                    };
                    (part("author"), part("contents"))
                })
                .filter(|(_, contents)| !contents.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Row {
        id: entity.identity.id.clone(),
        page: entity.page_index + 1,
        kind: kind_label(entity),
        color: kinds::rgb(entity.fields.get(if entity.kind == Kind::Shape {
            "strokeColor"
        } else {
            "color"
        })),
        text: match entity.kind {
            Kind::TextBox => text("text"),
            _ => text("contents"),
        },
        author: entity.author.clone().unwrap_or_default().trim().to_owned(),
        replies,
        deletable: entity.fields.get("readOnly") != Some(&Value::Bool(true)),
    }
}

/// Whether `row` matches the lowercased `query` (`matchesCommentQuery`).
fn matches(row: &Row, query: &str, kind: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let has = |text: &str| text.to_lowercase().contains(query);
    let page = row.page.to_string();
    has(&row.text)
        || row
            .replies
            .iter()
            .any(|(author, text)| has(author) || has(text))
        || has(&row.author)
        || has(kind)
        || [format!("p{page}"), format!("page {page}")]
            .iter()
            .any(|token| token.contains(query))
}

impl Viewer {
    /// The rows in view: the live annotations in page order, then top to bottom, filtered by the query.
    fn note_rows(&self, query: &str, cx: &gpui::App) -> Option<Vec<Row>> {
        let edits = self.document.as_ref()?.edits.as_ref()?;
        if !edits.ready() {
            return None;
        }
        let strings = &cx.global::<Settings>().active.strings;
        let query = query.trim().to_lowercase();
        let mut listed: Vec<&Entity> = edits.live().collect();
        let place = |entity: &Entity| {
            kinds::bounds(entity).map_or((0., 0.), |bounds| (bounds.top, bounds.left))
        };
        listed.sort_by(|a, b| {
            (a.page_index, place(a))
                .partial_cmp(&(b.page_index, place(b)))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Some(
            listed
                .into_iter()
                .map(row)
                .filter(|row| matches(row, &query, strings.text(row.kind)))
                .collect(),
        )
    }

    /// A row's press: the view goes to the annotation's page, with the annotation in view, and selects it.
    pub(super) fn focus_note(
        &mut self,
        id: &str,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entity) = self
            .document
            .as_ref()
            .and_then(|doc| doc.edits.as_ref())
            .and_then(|edits| edits.get(id))
        else {
            return;
        };
        let page = entity.page_index as usize + 1;
        // Marker space is the page as it shows without a view rotation.
        let y = kinds::bounds(entity)
            .filter(|_| self.rotation == 0)
            .map_or(0., |bounds| bounds.top);
        self.input("annotation-row", json!({"page": page}));
        self.reveal_at(page, y, cx);
        // Opening the tools here would move the row between the two clicks.
        self.editor.select(Some(id.to_owned()));
        // The keys that act on a selection (Delete, the arrows) go to the document.
        window.focus(&self.focus, cx);
        self.record(json!({"event":"annotation-focused","page":page}));
        cx.notify();
    }

    pub(super) fn clear_note_bounds(&mut self) {
        if !self.note_bounds.is_empty() {
            self.note_bounds.clear();
            self.rested = false;
        }
    }

    fn delete_note(&mut self, id: &str, cx: &mut Context<Self>) {
        self.editor.select(Some(id.to_owned()));
        self.delete_annotation(cx);
    }

    /// The Annotations tab's body: its filter and the rows.
    pub(super) fn notes_element(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let strings = active.strings.clone();
        let Some(sidebar) = self.tab.sidebar.as_mut() else {
            return div().into_any_element();
        };
        let field = sidebar
            .notes_query
            .get_or_insert_with(|| cx.new(|cx| Field::sidebar("", cx)))
            .clone();
        let query = field.read(cx).text().to_owned();
        let rows = self.note_rows(&query, cx);
        let inventory_notice = self
            .shared()
            .and_then(|shared| shared.read(cx).inventory().cloned())
            .filter(|inventory| !inventory.complete)
            .map(|inventory| {
                let mut details = Vec::new();
                if inventory
                    .omissions
                    .contains(&InventoryOmission::DocumentParseFailure)
                {
                    details.push(
                        strings
                            .text("annotations.inventoryIncompleteDocumentParseFailure")
                            .to_owned(),
                    );
                }
                if inventory.omissions.contains(&InventoryOmission::PageCap)
                    || inventory.omissions.contains(&InventoryOmission::RecordCap)
                {
                    details.push(
                        strings
                            .text("annotations.inventoryIncompleteScanLimit")
                            .to_owned(),
                    );
                }
                div()
                    .id("notes-inventory-incomplete")
                    .role(Role::Status)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.elevated)
                    .text_xs()
                    .child(
                        div().font_weight(gpui::FontWeight::SEMIBOLD).child(
                            strings
                                .text("annotations.inventoryIncompleteTitle")
                                .to_owned(),
                        ),
                    )
                    .children(
                        details
                            .into_iter()
                            .map(|detail| div().text_color(theme.muted).child(detail)),
                    )
            });
        let header = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted)
                    .child(strings.text("sidebar.searchAnnotations").to_owned()),
            )
            .child(field);
        let Some(rows) = rows else {
            self.clear_note_bounds();
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .child(header)
                .children(inventory_notice)
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted)
                        .child(strings.text("common.loading").to_owned()),
                )
                .into_any_element();
        };
        if rows.is_empty() {
            self.clear_note_bounds();
            let (title, hint) = if query.trim().is_empty() {
                (
                    "annotations.noAnnotationsFound",
                    "annotations.noAnnotationsHint",
                )
            } else {
                ("annotations.noMatchingAnnotations", "")
            };
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .child(header)
                .children(inventory_notice)
                .child(
                    div()
                        .id("notes-empty")
                        .role(Role::Status)
                        .flex()
                        .flex_col()
                        .gap_1()
                        .text_sm()
                        .child(strings.text(title).to_owned())
                        .when(!hint.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_color(theme.muted)
                                    .child(strings.text(hint).to_owned()),
                            )
                        }),
                )
                .into_any_element();
        }
        let mut hasher = DefaultHasher::new();
        rows.hash(&mut hasher);
        let key = hasher.finish();
        let sidebar = self.tab.sidebar.as_mut().unwrap();
        let state = match &sidebar.notes {
            Some((state, known)) if *known == key => state.clone(),
            _ => {
                let state = ListState::new(rows.len(), ListAlignment::Top, px(200.));
                sidebar.notes = Some((state.clone(), key));
                self.clear_note_bounds();
                state
            }
        };
        let rows = Rc::new(rows);
        let selection = self.editor.selected().map(str::to_owned);
        let entity = cx.entity();
        let page_word = strings.text("annotations.page").to_owned();
        let delete_label = strings.text("annotations.delete").to_owned();
        let listed = list(state, move |ix, _window, _cx| {
            let Some(row) = rows.get(ix) else {
                return div().into_any_element();
            };
            let kind = strings.text(row.kind).to_owned();
            let selected = row.selected(selection.as_deref());
            let heading = format!("{kind} · {page_word} {}", row.page);
            let id = row.id.clone();
            let (focus_id, delete_id, bounds_id) = (id.clone(), id.clone(), id.clone());
            let reply_count = row.replies.len();
            let focus_entity = entity.clone();
            let delete_entity = entity.clone();
            let bounds_entity = entity.clone();
            let chip = row.color.map(|[r, g, b]| {
                div()
                    .flex_none()
                    .size(px(10.))
                    .rounded_full()
                    .bg(gpui::rgb(u32::from_be_bytes([0, r, g, b])))
            });
            let mut body = div().flex().flex_col().flex_1().min_w_0().gap_1().child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(chip)
                    .child(div().flex_1().min_w_0().text_sm().child(heading.clone())),
            );
            if !row.text.is_empty() {
                body = body.child(div().text_sm().line_clamp(3).child(row.text.clone()));
            }
            if !row.author.is_empty() {
                body = body.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted)
                        .truncate()
                        .child(row.author.clone()),
                );
            }
            for (author, text) in &row.replies {
                body = body.child(
                    div()
                        .ml_2()
                        .pl_2()
                        .border_l_2()
                        .border_color(theme.border)
                        .flex()
                        .flex_col()
                        .text_sm()
                        .when(!author.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted)
                                    .truncate()
                                    .child(author.clone()),
                            )
                        })
                        .child(div().line_clamp(3).child(text.clone())),
                );
            }
            let delete = row.deletable.then(|| {
                div()
                    .id(("note-delete", ix))
                    .role(Role::Button)
                    .aria_label(format!("{delete_label} · {heading}"))
                    .keyboard_control(theme)
                    .flex_none()
                    .px_1()
                    .cursor_pointer()
                    .child(
                        gpui::svg()
                            .path("ph:trash")
                            .size(px(14.))
                            .text_color(theme.muted),
                    )
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default()
                    })
                    .on_click(move |_: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        delete_entity.update(cx, |viewer, cx| viewer.delete_note(&delete_id, cx));
                    })
            });
            div()
                .pb_1()
                .child(
                    div()
                        .id(("note-row", ix))
                        .role(Role::Button)
                        .aria_label(row.accessible_name(&heading))
                        .aria_selected(selected)
                        .keyboard_control(theme)
                        .relative()
                        .flex()
                        .gap_1()
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(if selected {
                            theme.primary
                        } else {
                            theme.border
                        })
                        .cursor_pointer()
                        .child(
                            canvas(
                                move |bounds: Bounds<Pixels>, _, cx| {
                                    bounds_entity.update(cx, |viewer, cx| {
                                        let entry = (bounds, reply_count);
                                        if viewer.note_bounds.get(&bounds_id) != Some(&entry) {
                                            viewer.note_bounds.insert(bounds_id.clone(), entry);
                                            // The diagnostic record follows the rows.
                                            viewer.rested = false;
                                            cx.notify();
                                        }
                                    })
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        )
                        .child(body)
                        .children(delete)
                        .on_click(move |event: &ClickEvent, window, cx| {
                            focus_entity.update(cx, |viewer, cx| {
                                viewer.focus_note(&focus_id, window, cx);
                                if event.click_count() == 2 {
                                    viewer.edit_selected(window, cx);
                                }
                            });
                        }),
                )
                .into_any_element()
        })
        .flex_1()
        .size_full();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .flex_1()
            .min_h_0()
            .child(header)
            .children(inventory_notice)
            .child(div().id("notes-list").flex_1().min_h_0().child(listed))
            .into_any_element()
    }

    /// The sidebar's tabs: Pages, Annotations, Bookmarks, and Search (C6, Handoff 12).
    pub(super) fn sidebar_tabs(&self, panel: Panel, cx: &mut Context<Self>) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let strings = active.strings.clone();
        let tab = |id: &'static str, which: Panel, key: &'static str, icon: &'static str| {
            let on = panel == which;
            div()
                .id(id)
                .role(Role::Tab)
                .keyboard_control(theme)
                .aria_label(strings.text(key).to_owned())
                .aria_selected(on)
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .rounded_md()
                .text_sm()
                .when(on, |d| d.bg(theme.selected))
                .cursor_pointer()
                .child(gpui::svg().path(icon).size(px(14.)).text_color(theme.text))
                .child(strings.text(key).to_owned())
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.show_sidebar_panel(which, window, cx)
                }))
        };
        let entity = cx.entity();
        div()
            .on_children_prepainted(move |bounds: Vec<Bounds<Pixels>>, _, cx| {
                entity.update(cx, |viewer, _| {
                    for (id, bounds) in [
                        "sidebar-pages",
                        "sidebar-annotations",
                        "sidebar-bookmarks",
                        "sidebar-search",
                    ]
                    .into_iter()
                    .zip(bounds)
                    {
                        viewer.sidebar_bounds.insert(id, bounds);
                    }
                })
            })
            .id("sidebar-tabs")
            .role(Role::TabList)
            .flex()
            // Four tabs wrap in a narrow sidebar rather than clip.
            .flex_wrap()
            .gap_1()
            .child(tab(
                "sidebar-pages",
                Panel::Pages,
                "sidebar.pages",
                "ph:file",
            ))
            .child(tab(
                "sidebar-annotations",
                Panel::Annotations,
                "sidebar.annotations",
                "ph:chat",
            ))
            .child(tab(
                "sidebar-bookmarks",
                Panel::Bookmarks,
                "sidebar.bookmarks",
                "ph:bookmark",
            ))
            .child(tab(
                "sidebar-search",
                Panel::Search,
                "sidebar.search",
                "ph:magnifying-glass",
            ))
            .into_any_element()
    }

    pub(super) fn show_sidebar_panel(
        &mut self,
        panel: Panel,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sidebar) = self.tab.sidebar.as_mut() else {
            return;
        };
        sidebar.panel = panel;
        self.note_bounds.clear();
        self.rested = false;
        let focus = match panel {
            Panel::Pages => {
                window.focus(&sidebar.focuses.rail, cx);
                None
            }
            Panel::Annotations => Some(
                sidebar
                    .notes_query
                    .get_or_insert_with(|| cx.new(|cx| Field::sidebar("", cx)))
                    .clone(),
            ),
            Panel::Bookmarks => {
                window.focus(&sidebar.focuses.outline, cx);
                None
            }
            Panel::Search => {
                let text = sidebar.text.clone();
                Some(
                    sidebar
                        .query
                        .get_or_insert_with(|| cx.new(|cx| Field::sidebar(&text, cx)))
                        .clone(),
                )
            }
        };
        if let Some(field) = focus {
            window.focus(&field.focus_handle(cx), cx);
        }
        self.record(json!({"event":"sidebar-panel","panel":format!("{panel:?}")}));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::annotations::Identity;

    fn entity(kind: Kind, fields: Value) -> Entity {
        Entity {
            kind,
            identity: Identity {
                id: "a".into(),
                pdf_ref: Some("8 0 R".into()),
            },
            page_index: 2,
            revision: 0,
            persisted_revision: 0,
            deleted: false,
            author: Some("Reviewer".into()),
            materialized: false,
            fields: fields.as_object().unwrap().clone(),
        }
    }

    #[test]
    fn a_row_reads_its_kind_text_and_replies_and_the_filter_matches_them() {
        let highlight = entity(
            Kind::TextMarkup,
            json!({"subtype": "Highlight", "contents": "Check this", "color": "#ffd400",
                "replies": [{"author": "Editor", "contents": "Done", "state": "Accepted"},
                    {"author": "Nobody", "contents": "  "}]}),
        );
        let found = row(&highlight);
        assert_eq!(found.kind, "annotations.highlightLabel");
        assert_eq!(found.page, 3);
        assert_eq!(found.color, Some([0xff, 0xd4, 0x00]));
        assert_eq!(found.replies, vec![("Editor".into(), "Done".into())]);
        assert_eq!(
            found.accessible_name("Highlight · Page 3"),
            "Highlight · Page 3 · Check this · Reviewer · Editor · Done"
        );
        assert!(found.selected(Some("a")) && found.deletable);
        for query in [
            "",
            "check",
            "done",
            "editor",
            "reviewer",
            "highlight",
            "p3",
            "page 3",
        ] {
            assert!(matches(&found, query, "highlight"), "{query}");
        }
        assert!(!matches(&found, "p4", "highlight"));
        let restored = Entity {
            identity: Identity {
                id: "a".into(),
                pdf_ref: None,
            },
            ..highlight
        };
        assert!(row(&restored).replies.is_empty(), "no object, no replies");
        let ink = entity(
            Kind::Shape,
            json!({"tool": "draw", "strokeColor": "#e11d48", "readOnly": true}),
        );
        let found = row(&ink);
        assert_eq!(found.kind, "annotations.freehandLineLabel");
        assert!(!found.deletable && !found.selected(None));
    }
}
