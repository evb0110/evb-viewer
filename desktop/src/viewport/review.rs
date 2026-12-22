//! The text review panel (A25, `toggle-text-review`), after Electron's `WorkspaceTextReview.vue`: the
//! current page's text beside the page, one editable paragraph per paragraph of its regions and table
//! cells. Edits are a draft of the document's for copying and DOCX; word-for-word corrections can be
//! applied to the OCR layer, as one undoable change of the document. Closing the document discards
//! drafts that were not applied.
//!
//! Its tools are one row the keyboard walks with Left and Right; Tab moves from the tools to the
//! paragraphs and between them, and Escape returns to the tools.
use super::Viewer;
use crate::{
    field::Field,
    ocr::{
        catalog::{self, Read},
        layout::{Direction, Kind},
        review::{self, Choice, Draft, Page},
    },
    shell::{settings::Settings, theme::Theme},
};
use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    KeyDownEvent, MouseButton, MouseDownEvent, Role, SharedString, Subscription, Task, Window, div,
    prelude::*, px,
};
use std::{path::PathBuf, rc::Rc};

const WIDTH: f32 = 400.;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tool {
    Previous,
    Next,
    Direction,
    Undo,
    Redo,
    Reset,
    CopyParagraph,
    CopyLines,
    CopyParagraphs,
    Apply,
    ExportDocx,
    Close,
}

enum State {
    Loading,
    Ready {
        /// Shared with every paragraph's observer: a page's text and layout are large.
        page: Rc<Page>,
        fields: Vec<Entity<Field>>,
    },
    Empty,
    Unavailable,
}

pub(super) struct Review {
    open: bool,
    /// The page, document generation and bytes the state was read from.
    key: Option<(usize, u64, PathBuf)>,
    state: State,
    focus: Option<FocusHandle>,
    tool: usize,
    active: Option<usize>,
    message: Option<(&'static str, bool)>,
    applying: bool,
    /// The page whose corrections were applied, to carry its paragraph directions to the new reading.
    applied: Option<Rc<Page>>,
    _load: Option<Task<()>>,
    _changes: Vec<Subscription>,
}

impl Default for Review {
    fn default() -> Self {
        Self {
            open: false,
            key: None,
            state: State::Loading,
            focus: None,
            tool: 0,
            active: None,
            message: None,
            applying: false,
            applied: None,
            _load: None,
            _changes: Vec::new(),
        }
    }
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

impl Viewer {
    pub(super) fn review_open(&self) -> bool {
        self.review.open
    }

    pub(super) fn review_applying(&self) -> bool {
        self.review.applying
    }

    pub(super) fn toggle_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.review.open = !self.review.open;
        if self.review.open {
            let focus = self
                .review
                .focus
                .get_or_insert_with(|| cx.focus_handle())
                .clone();
            self.review.key = None;
            self.refresh_review(cx);
            window.focus(&focus, cx);
        } else {
            self.review = Review::default();
            window.focus(&self.focus, cx);
        }
        self.record(serde_json::json!({"event": "text-review", "open": self.review.open}));
        cx.notify();
    }

    /// Reads the page again when the page shown, the document's bytes or its file changed.
    pub(super) fn refresh_review(&mut self, cx: &mut Context<Self>) {
        if !self.review.open {
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (generation, path) = {
            let document = shared.read(cx);
            (document.generation, document.view_path())
        };
        let key = (self.page, generation, path.clone());
        if self.review.key.as_ref() == Some(&key) {
            return;
        }
        self.review.key = Some(key);
        self.review.state = State::Loading;
        self.review.active = None;
        self.review._changes.clear();
        let number = self.page as u32;
        let read = cx
            .background_executor()
            .spawn(async move { catalog::read_page(&path, number) });
        self.review._load = Some(cx.spawn(async move |viewer, cx| {
            let read = read.await;
            let _ = viewer.update(cx, |viewer, cx| viewer.review_read(read, cx));
        }));
    }

    fn review_read(&mut self, read: Result<Read, crate::engine::Error>, cx: &mut Context<Self>) {
        self.review.state = match read {
            Ok(Read::Page(page)) => {
                if let (Some(applied), Some(shared)) =
                    (self.review.applied.take(), self.shared().cloned())
                {
                    shared.update(cx, |document, _| {
                        document.review.committed(&applied, Some(&page))
                    });
                }
                let page = Rc::new(page);
                let fields = self.review_fields(&page, cx);
                State::Ready { page, fields }
            }
            Ok(Read::Empty) => State::Empty,
            Ok(Read::Unavailable) | Err(_) => State::Unavailable,
        };
        self.record(
            serde_json::json!({"event": "text-review-page", "page": self.page,
            "ready": matches!(self.review.state, State::Ready { .. })}),
        );
        cx.notify();
    }

    fn review_draft(&self, page: &Page, cx: &App) -> Draft {
        self.shared().map_or_else(
            || Draft::new(page),
            |shared| shared.read(cx).review.get(page),
        )
    }

    /// One field per paragraph, holding the draft's text; each edit goes to the document's draft.
    fn review_fields(&mut self, page: &Rc<Page>, cx: &mut Context<Self>) -> Vec<Entity<Field>> {
        let draft = self.review_draft(page, cx);
        let applying = self.review.applying;
        self.review._changes.clear();
        let strings = cx.global::<Settings>().active.strings.clone();
        draft
            .paragraphs
            .iter()
            .map(|paragraph| {
                let label = crate::ocr::session::fill(
                    strings.text("textReview.paragraph"),
                    &[("number", (paragraph.id + 1).to_string())],
                );
                let text = paragraph.text.clone();
                let field = cx.new(|cx| {
                    let mut field = Field::paragraph(&text, label, WIDTH - 40., cx);
                    field.direction = match review::direction_of(paragraph) {
                        Direction::Rtl => crate::text_layout::BaseDirection::Rtl,
                        Direction::Ltr => crate::text_layout::BaseDirection::Ltr,
                    };
                    if applying {
                        field.set_read_only(true, cx);
                    }
                    field
                });
                let index = paragraph.id;
                let page = page.clone();
                self.review
                    ._changes
                    .push(cx.observe(&field, move |viewer, field, cx| {
                        if viewer.review.applying {
                            return;
                        }
                        let active_changed = viewer.review.active != Some(index);
                        viewer.review.active = Some(index);
                        let text = field.read(cx).text().to_owned();
                        if viewer
                            .review_draft(&page, cx)
                            .paragraphs
                            .get(index)
                            .is_some_and(|paragraph| paragraph.text == text)
                        {
                            if active_changed {
                                cx.notify();
                            }
                            return;
                        }
                        viewer.review_edit(&page, cx, |draft| {
                            let direction = draft.paragraphs[index].direction;
                            draft.edit(index, text, direction);
                        });
                    }));
                field
            })
            .collect()
    }

    fn set_review_read_only(&self, read_only: bool, cx: &mut Context<Self>) {
        if let State::Ready { fields, .. } = &self.review.state {
            for field in fields {
                field.update(cx, |field, cx| field.set_read_only(read_only, cx));
            }
        }
    }

    fn review_edit(
        &mut self,
        page: &Page,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Draft),
    ) {
        if self.review.applying {
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        shared.update(cx, |document, _| {
            let mut draft = document.review.get(page);
            change(&mut draft);
            document.review.put(page, draft);
        });
        self.review.message = None;
        cx.notify();
    }

    fn review_tools(&self, cx: &App) -> Vec<(Tool, String, bool)> {
        let State::Ready { page, .. } = &self.review.state else {
            return vec![(Tool::Close, text(cx, "common.close"), true)];
        };
        let draft = self.review_draft(page, cx);
        let active = self.review.active.and_then(|i| draft.paragraphs.get(i));
        let total = self.pages().len();
        let direction = match active.map(|p| p.direction) {
            Some(Choice::Ltr) => "LTR".to_owned(),
            Some(Choice::Rtl) => "RTL".to_owned(),
            Some(Choice::Auto) => format!(
                "{} · {}",
                text(cx, "textReview.auto"),
                match review::direction_of(active.unwrap()) {
                    Direction::Rtl => "RTL",
                    Direction::Ltr => "LTR",
                }
            ),
            None => text(cx, "textReview.auto"),
        };
        let locked = self.review.applying
            || self.shared().is_some_and(|s| {
                let d = s.read(cx);
                d.saving || d.correcting || d.ocr.active()
            });
        let mut tools = vec![
            (
                Tool::Previous,
                text(cx, "pageDropdown.previousPage"),
                self.page > 1,
            ),
            (
                Tool::Next,
                text(cx, "pageDropdown.nextPage"),
                self.page < total,
            ),
            (
                Tool::Direction,
                format!("{} {direction}", text(cx, "textReview.direction")),
                active.is_some(),
            ),
            (Tool::Undo, text(cx, "toolbar.undo"), !draft.undo.is_empty()),
            (Tool::Redo, text(cx, "toolbar.redo"), !draft.redo.is_empty()),
            (
                Tool::Reset,
                text(cx, "textReview.reset"),
                active.is_some_and(|p| p.text != p.source || p.direction != Choice::Auto),
            ),
            (
                Tool::CopyParagraph,
                text(cx, "textReview.copyParagraph"),
                active.is_some(),
            ),
            (Tool::CopyLines, text(cx, "textReview.lines"), true),
            (
                Tool::CopyParagraphs,
                text(cx, "textReview.paragraphs"),
                true,
            ),
        ];
        if review::correction(page, &draft.paragraphs).is_some() {
            tools.push((Tool::Apply, text(cx, "textReview.apply"), !locked));
        }
        tools.push((
            Tool::ExportDocx,
            text(cx, "toolbar.exportDocx"),
            !locked && !self.exporting(),
        ));
        tools.push((Tool::Close, text(cx, "common.close"), true));
        tools
    }

    fn review_activate(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        self.input("review", serde_json::json!({"tool": format!("{tool:?}")}));
        let State::Ready { page, .. } = &self.review.state else {
            if tool == Tool::Close {
                self.toggle_review(window, cx);
            }
            return;
        };
        let page = page.clone();
        let active = self.review.active;
        match tool {
            Tool::Previous if self.page > 1 => self.jump(self.page - 1),
            Tool::Next if self.page < self.pages().len() => self.jump(self.page + 1),
            Tool::Direction | Tool::Reset | Tool::Undo | Tool::Redo => {
                if self.review.applying {
                    return;
                }
                // A click can leave focus in a paragraph whose field we are
                // about to replace. Keep keyboard commands on the tool row.
                if self.review_typing(window, cx)
                    && let Some(focus) = &self.review.focus
                {
                    window.focus(focus, cx);
                }
                self.review_edit(&page, cx, |draft| match tool {
                    Tool::Direction => {
                        if let Some(i) = active {
                            let paragraph = &draft.paragraphs[i];
                            let next = match paragraph.direction {
                                Choice::Auto => Choice::Ltr,
                                Choice::Ltr => Choice::Rtl,
                                Choice::Rtl => Choice::Auto,
                            };
                            let text = paragraph.text.clone();
                            draft.edit(i, text, next);
                        }
                    }
                    Tool::Reset => {
                        if let Some(i) = active {
                            let source = draft.paragraphs[i].source.clone();
                            draft.edit(i, source, Choice::Auto);
                        }
                    }
                    _ => draft.step(tool == Tool::Undo),
                });
                // The fields show the draft again.
                let fields = self.review_fields(&page, cx);
                self.review.active = active;
                self.review.state = State::Ready { page, fields };
            }
            Tool::CopyParagraph | Tool::CopyLines | Tool::CopyParagraphs => {
                let draft = self.review_draft(&page, cx);
                let copied = match tool {
                    Tool::CopyLines => review::lines(&page, &draft.paragraphs),
                    Tool::CopyParagraph => active
                        .and_then(|i| draft.paragraphs.get(i))
                        .map(|p| review::join_lines(&p.text))
                        .unwrap_or_default(),
                    _ => draft
                        .paragraphs
                        .iter()
                        .map(|p| review::join_lines(&p.text))
                        .collect::<Vec<_>>()
                        .join("\n\n"),
                };
                cx.write_to_clipboard(ClipboardItem::new_string(copied));
                self.review.message = Some(("errors.runtime.copied", false));
            }
            Tool::Apply => self.review_apply(page, cx),
            Tool::ExportDocx => self.open_output(
                crate::shell::commands::Action::Reader(crate::shell::catalog::Command::ExportDocx),
                window,
                cx,
            ),
            Tool::Close => self.toggle_review(window, cx),
            _ => {}
        }
        cx.notify();
    }

    fn begin_review_apply(&mut self, cx: &mut Context<Self>) {
        self.review.applying = true;
        self.set_review_read_only(true, cx);
    }

    fn finish_review_apply(
        &mut self,
        page: Rc<Page>,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        self.review.applying = false;
        self.set_review_read_only(false, cx);
        match result {
            Ok(()) => {
                self.review.applied = Some(page);
                self.review.message = Some(("textReview.applied", false));
            }
            Err(_) => self.review.message = Some(("textReview.failed", true)),
        }
        cx.notify();
    }

    fn review_apply(&mut self, page: Rc<Page>, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let draft = self.review_draft(&page, cx);
        let Some(correction) = review::correction(&page, &draft.paragraphs) else {
            return;
        };
        let Some(task) =
            shared.update(cx, |document, cx| document.apply_correction(correction, cx))
        else {
            return;
        };
        self.begin_review_apply(cx);
        cx.spawn(async move |viewer, cx| {
            let result = task.await;
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.finish_review_apply(page, result, cx);
            });
        })
        .detach();
    }

    /// Whether the panel or one of its paragraphs has the keyboard.
    pub(super) fn review_focused(&self, window: &Window, cx: &App) -> bool {
        self.review.open
            && (self
                .review
                .focus
                .as_ref()
                .is_some_and(|f| f.is_focused(window))
                || matches!(&self.review.state, State::Ready { fields, .. }
                    if fields.iter().any(|f| f.focus_handle(cx).is_focused(window))))
    }

    /// Whether a review paragraph has the keyboard: the document's own shortcuts wait.
    pub(super) fn review_typing(&self, window: &Window, cx: &App) -> bool {
        self.review.open
            && matches!(&self.review.state, State::Ready { fields, .. }
                if fields.iter().any(|f| f.focus_handle(cx).is_focused(window)))
    }

    /// Tab, Escape and the tool row's keys. Returns whether the panel took the key.
    pub(super) fn review_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.review_focused(window, cx) {
            return false;
        }
        let key = event.keystroke.key.as_str();
        let shift = event.keystroke.modifiers.shift;
        let fields: Vec<Entity<Field>> = match &self.review.state {
            State::Ready { fields, .. } => fields.clone(),
            _ => Vec::new(),
        };
        let in_field = fields
            .iter()
            .position(|f| f.focus_handle(cx).is_focused(window));
        let tools = self.review_tools(cx);
        let focus = self
            .review
            .focus
            .clone()
            .expect("an open panel has a focus");
        match (key, in_field) {
            ("tab", Some(i)) => {
                let next = if shift {
                    i.checked_sub(1)
                } else {
                    Some(i + 1).filter(|n| *n < fields.len())
                };
                match next {
                    Some(n) => {
                        self.review.active = Some(n);
                        window.focus(&fields[n].focus_handle(cx), cx);
                    }
                    None => window.focus(&focus, cx),
                }
            }
            ("escape", Some(_)) => {
                self.review.active = None;
                window.focus(&focus, cx);
            }
            (_, Some(_)) => return false,
            ("tab", None) if !fields.is_empty() => {
                let n = if shift { fields.len() - 1 } else { 0 };
                self.review.active = Some(n);
                window.focus(&fields[n].focus_handle(cx), cx);
            }
            ("left" | "right", None) if !tools.is_empty() => {
                let len = tools.len();
                self.review.tool = if key == "left" {
                    (self.review.tool + len - 1) % len
                } else {
                    (self.review.tool + 1) % len
                };
            }
            ("enter" | "space", None) if !event.is_held => {
                if let Some((tool, _, true)) =
                    tools.get(self.review.tool.min(tools.len().saturating_sub(1)))
                {
                    let tool = *tool;
                    self.review_activate(tool, window, cx);
                }
            }
            ("escape", None) => window.focus(&self.focus, cx),
            _ => return false,
        }
        cx.notify();
        true
    }

    pub(super) fn review_element(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.review.open {
            return None;
        }
        self.refresh_review(cx);
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let tools = self.review_tools(cx);
        let focused = self
            .review
            .focus
            .as_ref()
            .is_some_and(|f| f.is_focused(window));
        let selected = self.review.tool.min(tools.len().saturating_sub(1));
        let caption = {
            let label = self.page_text();
            let physical = crate::ocr::session::fill(
                settings.active.strings.text("common.pdfPage"),
                &[("page", self.page.to_string())],
            );
            if label != self.page.to_string() {
                format!("{label} · {physical}")
            } else {
                physical
            }
        };
        let mut row = div().id("review-tools").flex().flex_wrap().gap_1();
        for (index, (tool, label, enabled)) in tools.into_iter().enumerate() {
            let current = focused && index == selected;
            let mut button = div()
                .id(SharedString::from(
                    format!("review-{tool:?}").to_lowercase(),
                ))
                .role(Role::Button)
                .aria_label(SharedString::from(label.clone()))
                .aria_selected(current)
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .text_sm()
                .when(current, |s| s.bg(theme.selected).aria_active_descendant())
                .child(label)
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                    window.prevent_default()
                });
            button = if enabled {
                button
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.selected))
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        viewer.review_activate(tool, window, cx)
                    }))
            } else {
                button
                    .opacity(0.45)
                    .aria_description(text(cx, "scanCleanup.settingsBadges.values.disabled"))
            };
            row = row.child(button);
        }
        let mut panel = div()
            .id("text-review")
            .role(Role::Region)
            .aria_label(SharedString::from(text(cx, "textReview.title")))
            .flex()
            .flex_col()
            .flex_none()
            .w(px(WIDTH))
            .h_full()
            .min_h_0()
            .gap_2()
            .p_2()
            .border_l_1()
            .border_color(theme.border)
            .bg(theme.chrome)
            .when_some(self.review.focus.clone(), |s, focus| s.track_focus(&focus))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_lg().child(text(cx, "textReview.title")))
                    .child(div().text_sm().text_color(theme.muted).child(caption)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted)
                    .whitespace_normal()
                    .child(text(cx, "textReview.draft")),
            )
            .child(row);
        let draft = match &self.review.state {
            State::Ready { page, .. } => Some((page.clone(), self.review_draft(page, cx))),
            _ => None,
        };
        if let Some((page, draft)) = &draft
            && draft.edited()
            && review::correction(page, &draft.paragraphs).is_none()
        {
            panel = panel.child(
                div()
                    .id("review-export-only")
                    .role(Role::Status)
                    .text_sm()
                    .text_color(theme.muted)
                    .whitespace_normal()
                    .child(text(cx, "textReview.exportOnly")),
            );
        }
        if let Some((key, error)) = self.review.message {
            let message = text(cx, key);
            panel = panel.child(
                div()
                    .id("review-message")
                    .role(if error { Role::Alert } else { Role::Status })
                    .aria_label(SharedString::from(message.clone()))
                    .text_sm()
                    .text_color(if error { theme.warning } else { theme.primary })
                    .whitespace_normal()
                    .child(message),
            );
        }
        let loading_visible = self
            .review_loading
            .active(matches!(self.review.state, State::Loading), cx);
        let body = match (&self.review.state, &draft) {
            (State::Ready { fields, .. }, Some((_, draft))) => {
                let mut list = div()
                    .id("review-paragraphs")
                    .flex()
                    .flex_col()
                    .gap_2()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll();
                for (index, region) in draft.regions.iter().enumerate() {
                    let mut block = div()
                        .id(("review-region", index))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .when(region.kind == Some(Kind::Table), |s| {
                            s.border_1().border_color(theme.border).rounded_md().p_1()
                        });
                    for group in &region.groups {
                        let mut column = div().flex().flex_col().gap_1();
                        if let Some(cell) = &group.cell {
                            column = column.child(
                                div().text_xs().text_color(theme.muted).child(format!(
                                    "{} · {}",
                                    cell.row + 1,
                                    cell.col + 1
                                )),
                            );
                        }
                        for &id in &group.paragraphs {
                            let active = self.review.active == Some(id);
                            column = column.child(
                                div()
                                    .id(("review-paragraph", id))
                                    .rounded_md()
                                    .border_1()
                                    .border_color(if active { theme.primary } else { theme.border })
                                    .p_1()
                                    .when(draft.paragraphs[id].kind == Some(Kind::Heading), |s| {
                                        s.text_lg()
                                    })
                                    .child(fields[id].clone())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                                            viewer.review.active = Some(id);
                                            cx.notify();
                                        }),
                                    ),
                            );
                        }
                        block = block.child(column);
                    }
                    list = list.child(block);
                }
                list.into_any_element()
            }
            (state, _) => {
                let key = match state {
                    State::Loading => loading_visible.then_some("common.loading"),
                    State::Unavailable => Some("textReview.unavailable"),
                    _ => Some("errors.ocr.noText"),
                };
                div()
                    .id("review-empty")
                    .role(Role::Status)
                    .text_sm()
                    .text_color(theme.muted)
                    .children(key.map(|k| text(cx, k)))
                    .into_any_element()
            }
        };
        Some(panel.child(body).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::layout::{Layout, Region};
    use gpui::EntityInputHandler;

    fn sample_page(paragraphs: &[&str]) -> Page {
        Page {
            number: 1,
            text: paragraphs.join("\n"),
            layout: Some(Layout {
                regions: vec![Region {
                    columns: vec![paragraphs.iter().map(|p| (*p).to_owned()).collect()],
                    direction: Direction::Ltr,
                    kind: None,
                    heading_level: None,
                    table: None,
                }],
            }),
            digest: "review-digest".into(),
        }
    }

    fn open_seeded_review(viewer: &mut Viewer, page: Page, cx: &mut Context<Viewer>) {
        viewer.review.open = true;
        viewer.review.focus = Some(cx.focus_handle());
        if let Some(shared) = viewer.shared().cloned() {
            let document = shared.read(cx);
            viewer.review.key = Some((viewer.page, document.generation, document.view_path()));
        }
        viewer.review_read(Ok(Read::Page(page)), cx);
    }

    fn paragraph_fields(viewer: &Viewer) -> Vec<Entity<Field>> {
        match &viewer.review.state {
            State::Ready { fields, .. } => fields.clone(),
            _ => panic!("expected review state to be Ready"),
        }
    }

    #[gpui::test]
    fn text_review_blocks_paragraph_edits_while_apply_is_in_flight(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("review-applying-readonly", cx);
        let page = sample_page(&["Helo World"]);

        view.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx)
        });
        cx.refresh().unwrap();
        cx.run_until_parked();

        let field = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[0].clone());
        let expected_page = Rc::new(page.clone());

        // Normal editing works before Apply starts.
        cx.update(|window, cx| {
            window.focus(&field.focus_handle(cx), cx);
            field.update(cx, |field, cx| {
                assert!(!field.is_read_only());
                assert!(field.accepts_text_input(window, cx));
                field.replace_text_in_range(Some(0..4), "Hello", window, cx);
            });
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert_eq!(field.read(cx).text(), "Hello World");
            assert_eq!(
                viewer.review_draft(&page, cx).paragraphs[0].text,
                "Hello World"
            );
        });

        // Start Apply: fields become read-only and reject typing, IME, editing actions, and stray draft edits.
        view.update(cx, |viewer, cx| {
            viewer.begin_review_apply(cx);
            assert!(viewer.review.applying);
        });
        cx.run_until_parked();

        let secondary_x = if cfg!(target_os = "macos") {
            "cmd-x"
        } else {
            "ctrl-x"
        };
        let secondary_v = if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        };
        let secondary_z = if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        };
        let secondary_shift_z = if cfg!(target_os = "macos") {
            "cmd-shift-z"
        } else {
            "ctrl-shift-z"
        };

        cx.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("PASTED".into()));
            window.focus(&field.focus_handle(cx), cx);
            field.update(cx, |field, cx| {
                assert!(field.is_read_only());
                assert!(!field.accepts_text_input(window, cx));
                field.replace_text_in_range(None, " EXTRA", window, cx);
                field.replace_and_mark_text_in_range(None, "IME", None, window, cx);
                field.select_everything(window, cx);
            });
        });
        cx.simulate_keystrokes(&format!(
            "backspace delete enter {secondary_x} {secondary_v} {secondary_z} {secondary_shift_z}"
        ));
        view.update(cx, |viewer, cx| {
            viewer.review_edit(&page, cx, |draft| {
                draft.edit(0, "Stray edit".into(), Choice::Auto);
            });
            // Rebuilt fields while applying stay read-only too.
            let rebuilt = viewer.review_fields(&expected_page, cx);
            assert!(rebuilt[0].read(cx).is_read_only());
            viewer.review.state = State::Ready {
                page: expected_page.clone(),
                fields: rebuilt,
            };
        });
        cx.run_until_parked();

        let field = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[0].clone());
        view.read_with(cx, |viewer, cx| {
            assert_eq!(field.read(cx).text(), "Hello World");
            assert_eq!(
                viewer.review_draft(&page, cx).paragraphs[0].text,
                "Hello World"
            );
        });

        // Apply error clears read-only, keeps the failure message, and re-enables editing.
        view.update(cx, |viewer, cx| {
            viewer.finish_review_apply(expected_page.clone(), Err("engine".into()), cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert!(!viewer.review.applying);
            assert!(!field.read(cx).is_read_only());
            assert_eq!(viewer.review.message, Some(("textReview.failed", true)));
        });
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                assert!(field.accepts_text_input(window, cx));
                field.replace_text_in_range(None, "!", window, cx);
            });
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert_eq!(field.read(cx).text(), "Hello World!");
            assert_eq!(
                viewer.review_draft(&page, cx).paragraphs[0].text,
                "Hello World!"
            );
        });

        // Apply success also clears read-only and keeps the applied status message intact.
        view.update(cx, |viewer, cx| {
            viewer.begin_review_apply(cx);
            viewer.finish_review_apply(expected_page.clone(), Ok(()), cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert!(!viewer.review.applying);
            assert!(!field.read(cx).is_read_only());
            assert_eq!(viewer.review.message, Some(("textReview.applied", false)));
        });

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn text_review_undo_then_caret_click_preserves_redo(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("review-undo-caret-redo", cx);
        let page = sample_page(&["original text", "second paragraph"]);

        view.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx)
        });
        cx.refresh().unwrap();
        cx.run_until_parked();

        // 1. Edit paragraph 0.
        let field = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[0].clone());
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_text_in_range(Some(0..8), "updated", window, cx);
            });
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert_eq!(
                viewer.review_draft(&page, cx).paragraphs[0].text,
                "updated text"
            );
        });

        // 2. Undo the edit.
        view.update_in(cx, |viewer, window, cx| {
            viewer.review_activate(Tool::Undo, window, cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            let draft = viewer.review_draft(&page, cx);
            assert_eq!(draft.paragraphs[0].text, "original text");
            assert_eq!(draft.redo.len(), 1);
        });

        // 3. Move caret in paragraph 0 (simulating a click that notifies observers)
        //    and also exercise a no-op Draft::edit directly.
        let field_after_undo = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[0].clone());
        cx.update(|window, cx| {
            field_after_undo.update(cx, |field, cx| {
                field.set_selected_text_range(3..3, window, cx);
            });
        });
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            viewer.review_edit(&page, cx, |draft| {
                draft.edit(0, "original text".into(), Choice::Auto);
            });
        });
        view.read_with(cx, |viewer, cx| {
            let draft = viewer.review_draft(&page, cx);
            assert_eq!(draft.paragraphs[0].text, "original text");
            assert_eq!(
                draft.redo.len(),
                1,
                "caret move and no-op edit must keep the redo stack intact"
            );
        });

        // 4. Moving into paragraph 1 without editing text updates `active` while preserving redo.
        let second_field = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[1].clone());
        cx.update(|window, cx| {
            second_field.update(cx, |field, cx| {
                field.set_selected_text_range(2..2, window, cx);
            });
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert_eq!(
                viewer.review.active,
                Some(1),
                "moving into another paragraph without editing must update active"
            );
            assert_eq!(
                viewer.review_draft(&page, cx).redo.len(),
                1,
                "moving into another paragraph without editing must preserve redo"
            );
        });

        // 5. Redo restores the edit on paragraph 0.
        view.update_in(cx, |viewer, window, cx| {
            viewer.review_activate(Tool::Redo, window, cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            let draft = viewer.review_draft(&page, cx);
            assert_eq!(draft.paragraphs[0].text, "updated text");
            assert!(draft.redo.is_empty());
            assert_eq!(paragraph_fields(viewer)[0].read(cx).text(), "updated text");
        });

        // 6. After moving into paragraph 1 without editing, Direction applies to paragraph 1.
        let second_after_redo = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[1].clone());
        cx.update(|window, cx| {
            second_after_redo.update(cx, |field, cx| {
                field.set_selected_text_range(1..1, window, cx);
            });
        });
        cx.run_until_parked();
        view.update_in(cx, |viewer, window, cx| {
            assert_eq!(viewer.review.active, Some(1));
            viewer.review_activate(Tool::Direction, window, cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            let draft = viewer.review_draft(&page, cx);
            assert_eq!(draft.paragraphs[0].direction, Choice::Auto);
            assert_eq!(draft.paragraphs[1].direction, Choice::Ltr);
        });

        std::fs::remove_dir_all(dir).unwrap();
    }
}
