//! Says where a link on the page goes before it is followed: the page, or the
//! web address with its host in sight. Shown after the usual delay under a
//! resting pointer, and at once for the link that has the keyboard.
use super::Viewer;
use crate::{
    history::annotations::Kind,
    selection::layer::{LinkKey, LinkTarget},
    shell::settings::Settings,
    ui,
};
use gpui::{AnyElement, Bounds, Context, CursorStyle, Pixels, Point, Task, Window};

/// Three lines of a tooltip hold about this many characters.
const ADDRESS: usize = 120;
/// Of a longer host its end is shown: that part names the owner.
const HOST: usize = 90;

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

fn cut(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let kept: String = text.chars().take(limit - 1).collect();
    format!("{kept}\u{2026}")
}

/// A web address in at most three lines. Its host always shows, also behind a
/// long user name that poses as one.
fn address(url: &url::Url) -> String {
    let whole = url.as_str();
    let named = !url.username().is_empty() || url.password().is_some();
    let Some(host) = url.host_str().filter(|_| named || whole.len() > ADDRESS) else {
        return cut(whole, ADDRESS);
    };
    let host = match host.len().checked_sub(HOST).and_then(|at| host.get(at..)) {
        Some(end) if host.len() > HOST => format!("\u{2026}{end}"),
        _ => host.to_owned(),
    };
    let port = url
        .port()
        .map_or_else(String::new, |port| format!(":{port}"));
    let start = format!(
        "{}://{}{host}{port}",
        url.scheme(),
        if named { "\u{2026}@" } else { "" }
    );
    cut(
        &format!("{start}{}", &url[url::Position::BeforePath..]),
        ADDRESS,
    )
}

impl Viewer {
    /// The link a click at `position` would follow.
    fn link_under(&self, position: Point<Pixels>) -> Option<LinkKey> {
        let doc = self.document.as_ref()?;
        let key = doc.text.link_key(position)?;
        if self.page_cursor_at(position) != CursorStyle::PointingHand {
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
        cx: &mut Context<Self>,
    ) {
        let key = if pressed {
            None
        } else {
            self.link_under(position)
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
        ui::arm_tooltips(cx);
        self.link_tip.delay = Some(cx.spawn(async move |viewer, cx| {
            cx.background_executor().timer(ui::TOOLTIP_DELAY).await;
            let _ = viewer.update(cx, |viewer, cx| {
                if viewer.link_tip.hovered == Some(key) && !ui::is_dismissed(cx) {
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

    fn link_name(&self, target: &LinkTarget, cx: &gpui::App) -> String {
        let strings = &cx.global::<Settings>().active.strings;
        let key = match target {
            LinkTarget::Page(page, _) => {
                let name = self
                    .document
                    .as_ref()
                    .and_then(|doc| doc.labels.label(*page))
                    .unwrap_or_else(|| page.to_string());
                return strings
                    .text("searchResults.page")
                    .replace("{page}", &format!("\u{2068}{name}\u{2069}"));
            }
            LinkTarget::External(url) => return address(url),
            LinkTarget::FirstPage => "pageDropdown.firstPage",
            LinkTarget::LastPage => "pageDropdown.lastPage",
            LinkTarget::NextPage => "pageDropdown.nextPage",
            LinkTarget::PrevPage => "pageDropdown.previousPage",
        };
        strings.text(key).to_owned()
    }

    pub(super) fn link_tooltip(&self, window: &Window, cx: &gpui::App) -> Option<AnyElement> {
        let text = &self.document.as_ref()?.text;
        if self.capture.active()
            || self.area_armed
            || self.drag.is_some()
            || self.editor.tool.is_some()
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
        let label = self.link_name(&text.link_target(key)?, cx);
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
    use super::address;
    use crate::{selection::tests::linked_page, ui, viewport::tab::tests::editable_tab};
    use gpui::{Modifiers, VisualTestContext, point, px};
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn a_long_address_keeps_its_host_in_sight() {
        let shown = |raw: &str| address(&url::Url::parse(raw).unwrap());
        assert_eq!(
            shown("https://example.org/a?b#c"),
            "https://example.org/a?b#c"
        );
        assert_eq!(shown("mailto:a@example.org"), "mailto:a@example.org");
        let path = shown(&format!("https://example.org:8080/{}", "a".repeat(200)));
        assert!(path.starts_with("https://example.org:8080/aaa"), "{path}");
        assert_eq!(path.chars().count(), 120);
        assert_eq!(
            shown("https://user:pass@example.org/x"),
            "https://\u{2026}@example.org/x"
        );
        // A user name that poses as the host does not hide the real one.
        let posing = shown(&format!(
            "https://example.com{}@evil.example/x",
            "-".repeat(200)
        ));
        assert_eq!(posing, "https://\u{2026}@evil.example/x");
        let deep = shown(&format!("https://{}evil.example/x", "www.".repeat(40)));
        assert!(deep.ends_with("www.evil.example/x"), "{deep}");
        assert!(deep.chars().count() <= 120);
    }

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
                        "url": "https://example.org/paper"}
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
        assert_eq!(said(cx).as_deref(), Some("https://example.org/paper"));
        cx.simulate_mouse_move(beside, None, Modifiers::none());
        draw(cx);
        assert_eq!(said(cx), None);

        // The keyboard needs no delay.
        cx.simulate_keystrokes("tab");
        draw(cx);
        assert_eq!(said(cx).as_deref(), Some("Page \u{2068}2\u{2069}"));
        cx.simulate_keystrokes("tab");
        draw(cx);
        assert_eq!(said(cx).as_deref(), Some("https://example.org/paper"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
