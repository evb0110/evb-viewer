//! The license, the privacy policy and the third-party notices, read inside the Settings page.
use super::*;
use gpui::{ListAlignment, ListState, list};

pub(super) const LICENSE: &str = "about.licenseLinkLabel";
pub(super) const NOTICES: &str = "about.thirdPartyNoticesLinkLabel";
pub(super) const PRIVACY: &str = "about.privacyPolicyLinkLabel";
const NOTICES_URL: &str = "https://github.com/evb0110/evb-viewer/blob/main/THIRD_PARTY_NOTICES.md";

/// `TextView` parses at most 4 KiB before its first layout, so a longer row would appear late.
const PIECE_BYTES: usize = 3500;

/// The text open in place of the settings or of About.
pub(super) struct LegalText {
    pieces: Rc<[SharedString]>,
    list: ListState,
}

impl LegalText {
    fn new(pieces: Vec<SharedString>) -> Self {
        Self {
            list: ListState::new(pieces.len(), ListAlignment::Top, px(200.)),
            pieces: pieces.into(),
        }
    }
}

/// Writes one line of plain text as Markdown that shows the same characters.
fn literal(line: &str) -> String {
    let mut rest = line.trim_start();
    // The view drops ordinary spaces at the start of a line.
    let mut out = "\u{a0}".repeat(line.len() - rest.len());
    while let Some(first) = rest.chars().next() {
        if rest.starts_with("https://") || rest.starts_with("http://") {
            let end = rest.find(|c: char| c.is_whitespace() || "<>\"`".contains(c));
            let url = rest[..end.unwrap_or(rest.len())].trim_end_matches(['.', ',', ';', ')']);
            out.extend(["<", url, ">"]);
            rest = &rest[url.len()..];
            continue;
        }
        if first.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(first);
        rest = &rest[first.len_utf8()..];
    }
    out
}

/// Plain text as Markdown list rows, cut between paragraphs. `=== Name ===` is a heading.
fn pieces(source: &str) -> Vec<SharedString> {
    let lines: Vec<&str> = source.lines().map(str::trim_end).collect();
    let mut pieces = vec![String::new()];
    let paragraphs = lines.split(|line| line.is_empty());
    for paragraph in paragraphs.filter(|lines| !lines.is_empty()) {
        let heading = paragraph[0].strip_prefix("=== ");
        let markdown = match heading.and_then(|line| line.strip_suffix(" ===")) {
            Some(name) => format!("## {}", literal(name)),
            None => paragraph
                .iter()
                .map(|line| literal(line))
                .collect::<Vec<_>>()
                .join("\\\n"),
        };
        match pieces.last_mut() {
            Some(last) if last.is_empty() => *last = markdown,
            Some(last) if last.len() + markdown.len() <= PIECE_BYTES => {
                last.extend(["\n\n", &markdown]);
            }
            _ => pieces.push(markdown),
        }
    }
    pieces.into_iter().map(SharedString::from).collect()
}

impl Viewer {
    pub(super) fn open_legal_text(
        &mut self,
        title: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // `export-shell.mjs` puts the whole policy here.
        let privacy = text(cx, "about.sentryAcknowledgement.privacyNotice");
        let read = cx.background_spawn(async move {
            let text = match title {
                LICENSE => include_str!("../../../../LICENSE").to_owned(),
                PRIVACY => privacy,
                _ => {
                    let path = packaged_notices(&std::env::current_exe().ok()?)?;
                    std::fs::read_to_string(path).ok()?
                }
            };
            Some(pieces(&text))
        });
        cx.spawn_in(window, async move |viewer, cx| {
            let read = read.await;
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                // An unpackaged build ships no notices.
                let Some(pieces) = read else {
                    return cx.open_url(NOTICES_URL);
                };
                if let Some(page) = &mut viewer.controls.settings_page {
                    page.legal = Some(LegalText::new(pieces));
                    window.focus(&viewer.focus, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Scrolls the open text with the keyboard. False for any other key.
    pub(in crate::viewport::controls) fn legal_text_key(&self, key: &str) -> bool {
        let page = self.controls.settings_page.as_ref();
        let Some(LegalText { list, .. }) = page.and_then(|page| page.legal.as_ref()) else {
            return false;
        };
        let line = px(tokens::TEXT_SIZE_BODY * tokens::LINE_HEIGHT_BODY);
        let screen = (list.viewport_bounds().size.height - line).max(line);
        match key {
            "up" => list.scroll_by(-line),
            "down" => list.scroll_by(line),
            "pageup" => list.scroll_by(-screen),
            "pagedown" => list.scroll_by(screen),
            "home" => list.scroll_to(Default::default()),
            "end" => list.scroll_to_end(),
            _ => return false,
        }
        true
    }
}

pub(super) fn element(legal: &LegalText, back: AnyElement, scale: f32) -> AnyElement {
    let (pieces, state) = (legal.pieces.clone(), legal.list.clone());
    // The scrollbar counts a piece as 900 px until it is seen. The list forgets this with its width.
    let guess = move |_, _: &mut Window, _: &mut App| state.with_uniform_item_height(px(900.));
    let rows = list(legal.list.clone(), move |ix, _, cx| {
        let (id, body) = (("legal-text", ix), pieces[ix].clone());
        div()
            // The gap `ui::markdown` keeps between its own paragraphs.
            .pb(gpui::rems(tokens::SPACE_7XL / tokens::FONT_SIZE_BASE))
            .pr(px(tokens::SPACE_12XL * scale))
            .child(ui::markdown(
                id,
                body,
                Default::default(),
                None,
                None,
                None,
                cx,
            ))
            .into_any_element()
    });
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .gap(px(tokens::SPACE_9XL * scale))
        .child(div().flex().child(back))
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(rows.size_full())
                .child(gpui::canvas(guess, |_, _, _, _| {}).absolute())
                .vertical_scrollbar(&legal.list),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, VisualTestContext};
    use gpui_component::text::TextViewState;

    fn click(id: &'static str, cx: &mut VisualTestContext) {
        let at = cx.debug_bounds(id).expect(id).center();
        cx.simulate_click(at, Modifiers::default());
        cx.run_until_parked();
    }

    /// The characters a reader sees in a piece of the open text.
    fn shown(view: &Entity<Viewer>, piece: usize, cx: &mut VisualTestContext) -> String {
        cx.update(|_, cx| {
            let page = view.read(cx).controls.settings_page.as_ref().unwrap();
            let markdown = page.legal.as_ref().unwrap().pieces[piece].clone();
            let state = cx.new(|cx| TextViewState::markdown(&markdown, cx));
            state.update(cx, |state, cx| {
                state.select_all(cx);
                state.selected_text()
            })
        })
    }

    fn top(view: &Entity<Viewer>, cx: &mut VisualTestContext) -> usize {
        cx.update(|_, cx| {
            let page = view.read(cx).controls.settings_page.as_ref().unwrap();
            page.legal
                .as_ref()
                .unwrap()
                .list
                .logical_scroll_top()
                .item_ix
        })
    }

    #[gpui::test]
    fn each_text_opens_inside_and_back_or_escape_returns(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("legal-texts", cx);
        cx.simulate_resize(gpui::size(px(1024.), px(900.)));
        super::super::tests::open_on_empty_tab(&view, cx);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.show_acknowledgements(AboutFrom::Settings, cx)
            })
        });
        cx.run_until_parked();

        click("settings-about-license", cx);
        assert!(shown(&view, 0, cx).contains("OTHER DEALINGS IN THE"));
        click("settings-about-back", cx);
        assert!(cx.debug_bounds("settings-about-page").is_some());

        click("settings-about-privacy", cx);
        assert!(shown(&view, 0, cx).contains("How EVB Viewer handles documents"));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-about-page").is_some());
        assert_eq!(cx.opened_url(), None);

        // The test program has no packaged notices.
        click("settings-about-notices", cx);
        assert_eq!(cx.opened_url().as_deref(), Some(NOTICES_URL));
        assert!(cx.debug_bounds("settings-about-page").is_some());

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-filter").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn plain_text_keeps_its_characters_and_paragraphs(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("legal-plain", cx);
        cx.simulate_resize(gpui::size(px(1024.), px(900.)));
        super::super::tests::open_on_empty_tab(&view, cx);
        let odd = "# 1. *Terms* <b> & [x](y) a_b_c\n    (c) me@example.org, see\n===========\n  * <https://example.org/a_b>. | `code`";
        let long: String = (0..200)
            .map(|n| format!("\n\nstart {n}\n{}\nend {n}", "word ".repeat(40)))
            .collect();
        let cut = pieces(&long);
        assert!(cut.len() > 5);
        for piece in &cut {
            let last = piece.lines().last().unwrap();
            assert!(piece.starts_with("start ") && last.starts_with("end "));
        }
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let text = pieces(&(odd.to_owned() + &long));
                let page = viewer.controls.settings_page.as_mut().unwrap();
                page.legal = Some(LegalText::new(text));
                window.focus(&viewer.focus, cx);
                cx.notify();
            })
        });
        cx.run_until_parked();
        let below = cx.update(|_, cx| {
            let page = view.read(cx).controls.settings_page.as_ref().unwrap();
            let list = &page.legal.as_ref().unwrap().list;
            list.max_offset_for_scrollbar().y
        });
        // The scrollbar knows of the pieces nobody has seen yet.
        assert!(below > px(800. * (cut.len() - 1) as f32), "{below:?}");
        let text = shown(&view, 0, cx).replace('\u{a0}', " ");
        assert!(text.starts_with(odd), "{text}");
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        assert!(top(&view, cx) > 0);
        cx.simulate_keystrokes("home");
        cx.run_until_parked();
        assert_eq!(top(&view, cx), 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
