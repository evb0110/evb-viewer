//! Says where a link on the page goes before it is followed: the page, or the
//! web address with its host in sight. Shown after the usual delay under a
//! resting pointer, and at once for the link that has the keyboard.
use super::Viewer;
use crate::{history::annotations::Kind, selection::layer::LinkKey, shell::settings::Settings, ui};
use gpui::{AnyElement, Bounds, Context, CursorStyle, Pixels, Point, Task, Window};

#[derive(Default)]
pub(super) struct LinkTip {
    hovered: Option<LinkKey>,
    /// With the link's place: a page that moves takes the tooltip away.
    shown: Option<(LinkKey, Bounds<Pixels>)>,
    delay: Option<Task<()>>,
}

impl LinkTip {
    /// Stays closed until the pointer comes back to the link.
    pub(super) fn close(&mut self) {
        self.shown = None;
        self.delay = None;
    }
}

impl Viewer {
    /// The link a click at `position` would follow.
    fn link_under(&self, position: Point<Pixels>, cx: &gpui::App) -> Option<LinkKey> {
        let doc = self.document.as_ref()?;
        let key = doc.text.link_key(position)?;
        if self.page_cursor_at(position, cx) != CursorStyle::PointingHand {
            return None;
        }
        let covered = doc.note_entity_at(position).is_some()
            || doc
                .entity_at_with_selection(position, &self.editor.selected)
                .is_some_and(|entity| entity.kind != Kind::TextMarkup);
        (!covered).then_some(key)
    }

    pub(super) fn link_tip_hover(
        &mut self,
        position: Point<Pixels>,
        pressed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = if pressed {
            None
        } else {
            self.link_under(position, cx)
        };
        if self.link_tip.hovered == key {
            return;
        }
        self.link_tip_leave(cx);
        let bounds = key.and_then(|key| self.document.as_ref()?.text.link_bounds(key));
        let (Some(key), Some(bounds)) = (key, bounds) else {
            return;
        };
        self.link_tip.hovered = Some(key);
        ui::WindowOverlays::arm_tooltips(window, cx);
        self.link_tip.delay = Some(cx.spawn_in(window, async move |viewer, cx| {
            cx.background_executor().timer(ui::TOOLTIP_DELAY).await;
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                if viewer.link_tip.hovered == Some(key)
                    && !ui::WindowOverlays::tooltips_dismissed(window, cx)
                {
                    viewer.link_tip.shown = Some((key, bounds));
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn link_tip_leave(&mut self, cx: &mut Context<Self>) {
        if self.link_tip.hovered.take().is_some() {
            self.link_tip.close();
            cx.notify();
        }
    }

    pub(super) fn link_tooltip(&self, window: &Window, cx: &gpui::App) -> Option<AnyElement> {
        let doc = self.document.as_ref()?;
        let text = &doc.text;
        if self.capture.active()
            || self.area.is_some()
            || self.drag.is_some()
            || self.tool_in_hand(cx).is_some()
            || text.dragging()
        {
            return None;
        }
        let key = match (self.link_tip.shown, self.link_tip.hovered) {
            (Some((key, at)), _) => (text.link_bounds(key) == Some(at)).then_some(key),
            (None, Some(_)) => None,
            (None, None) => text
                .focused_link()
                .filter(|_| self.focus.is_focused(window)),
        }?;
        let pane = self.page_hitbox.as_ref()?.bounds;
        let bounds = text.link_bounds(key)?.intersect(&pane);
        if bounds.is_empty() {
            return None;
        }
        let label = text
            .link_target(key)?
            .label(&cx.global::<Settings>().active.strings, &doc.labels);
        ui::note_tooltip_overlay(
            "link-tooltip",
            label.into(),
            bounds,
            window.viewport_size().width,
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::{selection::tests::linked_page, ui, viewport::tab::tests::editable_tab};
    use gpui::{Modifiers, VisualTestContext, point, px};
    use serde_json::json;
    use std::time::Duration;

    #[gpui::test]
    fn a_link_says_where_it_goes_to_the_pointer_and_the_keyboard(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("link-tip", cx);
        cx.simulate_accessibility_activation();
        let draw = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        let wait = |cx: &mut VisualTestContext| {
            cx.background_executor
                .advance_clock(ui::TOOLTIP_DELAY + Duration::from_millis(20));
            draw(cx);
        };
        // What the open tooltip says.
        let said = |cx: &mut VisualTestContext| {
            cx.update(|window, _| {
                crate::ui::a11y_nodes(window)
                    .values()
                    .find(|node| node["aria"]["role"] == "Tooltip")
                    .and_then(|node| node["aria"]["label"].as_str())
                    .map(str::to_owned)
            })
        };
        let [page, web, beside] = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                let place = doc.text.placement(1).unwrap();
                doc.text = linked_page(json!([
                    {"subtype": "Link", "id": "a", "rect": [100, 680, 150, 720], "dest": [1]},
                    {"subtype": "Link", "id": "b", "rect": [200, 680, 250, 720],
                        "url": "https://reader:secret@example.org/paper"},
                    {"subtype": "Link", "id": "c", "rect": [350, 680, 400, 720],
                        "action": "NextPage"}
                ]));
                doc.text.place(std::iter::once(place));
                window.focus(&viewer.focus, cx);
                cx.notify();
                let [a, _, _, d, x, y] = place.matrix;
                [110., 210., 300.].map(|u| point(px((a * u + x) as f32), px((d * 700. + y) as f32)))
            })
        });
        draw(cx);
        cx.simulate_mouse_move(page, None, Modifiers::none());
        draw(cx);
        assert_eq!(said(cx), None, "not before the usual delay");
        wait(cx);
        assert_eq!(said(cx).as_deref(), Some("Page \u{2068}2\u{2069}"));
        cx.simulate_mouse_move(web, None, Modifiers::none());
        wait(cx);
        let address = "https://\u{2026}@example.org/paper";
        assert_eq!(said(cx).as_deref(), Some(address));
        cx.simulate_mouse_move(beside, None, Modifiers::none());
        draw(cx);
        assert_eq!(said(cx), None);

        // Both the active link and its tooltip follow the current locale and labels.
        cx.update(|_, cx| {
            use crate::shell::{catalog, settings::Settings};
            cx.global_mut::<Settings>().active.strings =
                catalog::Strings::new(catalog::language("de"));
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                doc.labels = crate::page_labels::PageLabels::from_report(
                    json!([{"pageIndex": 0, "style": "r", "start": 1}]),
                    doc.pages.len(),
                );
                cx.notify();
            });
        });
        draw(cx);
        let check = |cx: &mut VisualTestContext, expected: &str| {
            draw(cx);
            assert_eq!(said(cx).as_deref(), Some(expected));
            cx.update(|window, cx| {
                let raw = window.debug_a11y_tree_json().unwrap();
                assert!(!raw.contains("reader:secret"));
                let tree: serde_json::Value = serde_json::from_str(&raw).unwrap();
                let document =
                    &tree["nodes"][tree["gpui_focus"].as_str().expect("focused document")];
                assert_eq!(document["aria"]["role"], "Document");
                let doc = view.read(cx).document.as_ref().unwrap();
                let active = doc.text.active_descendant.take().expect("focused link");
                let active = active.0.to_string();
                let children = |node: &serde_json::Value| {
                    let ids = node["children"].as_array().cloned().unwrap_or_default();
                    ids.into_iter()
                        .map(|id| &tree["nodes"][id.as_str().unwrap()])
                };
                let node = children(document)
                    .flat_map(children)
                    .find(|node| node["accesskit_id"] == active.as_str())
                    .expect("active link on a page of the focused document");
                let node = &node["aria"];
                assert_eq!(node["role"], "Link");
                assert_eq!(node["label"], expected);
                assert!(
                    node["on_action"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|action| action == "Focus")
                );
            });
        };
        cx.simulate_keystrokes("tab");
        check(cx, "Seite \u{2068}ii\u{2069}");
        cx.simulate_keystrokes("tab");
        check(cx, address);
        cx.simulate_keystrokes("tab");
        check(cx, "Nächste Seite");
        cx.simulate_keystrokes("shift-tab");
        check(cx, address);
        // Use the same focus handler as the platform's accessibility action.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let text = &viewer.document.as_ref().unwrap().text;
                let key = text.link_key(page).unwrap();
                let Some(crate::selection::layer::LinkTarget::External(url)) =
                    text.link_target(text.link_key(web).unwrap())
                else {
                    panic!("missing web target");
                };
                assert_eq!(url.as_str(), "https://reader:secret@example.org/paper");
                viewer.focus_link(key, window, cx);
            });
        });
        check(cx, "Seite \u{2068}ii\u{2069}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
