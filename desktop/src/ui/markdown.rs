//! Markdown view wrapper (D32 / C3): `gpui_component::text::TextView` themed
//! with Next's tokens, safe external link routing via Track A's
//! `selection::external_url`, and localized per-block code Copy actions.

use crate::shell::{settings::Settings, theme::Theme};
use crate::ui::tokens;
use gpui::{
    App, ClickEvent, ClipboardItem, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StyleRefinement, Styled as _, div,
    prelude::FluentBuilder as _, px, rems,
};
use gpui_component::{
    highlighter::HighlightTheme,
    text::{TextView, TextViewStyle},
};
use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

/// Caller-supplied localized labels for Markdown controls (zero library
/// `rust-i18n` text).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownLabels {
    pub copy_code: SharedString,
    pub copied_code: SharedString,
}

/// Callback fired when a fenced code block's Copy button is pressed:
/// `(block_key, code_text, cx)`.
pub type CodeCopyHandler = Arc<dyn Fn(usize, String, &mut App) + Send + Sync>;

/// Approves and normalizes a Markdown link destination through Track A's
/// external-URL helper (`http:`, `https:`, `mailto:` only).
fn approved_url(raw: &str) -> Option<url::Url> {
    crate::selection::external_url(raw)
}

fn text_view_style(dark: bool) -> TextViewStyle {
    let theme = Theme::new(dark);
    let code_block = StyleRefinement::default()
        .rounded(px(tokens::RADIUS_MD))
        .border_1()
        .border_color(theme.border)
        .bg(theme.overlay)
        .font_family(tokens::FONT_MONO[0])
        .text_xs();
    TextViewStyle {
        paragraph_gap: rems(tokens::SPACE_3XL / tokens::FONT_SIZE_BASE),
        heading_base_font_size: px(tokens::TEXT_SIZE_BODY),
        highlight_theme: if dark {
            HighlightTheme::default_dark()
        } else {
            HighlightTheme::default_light()
        },
        code_block,
        is_dark: dark,
        ..TextViewStyle::default()
    }
}

/// Renders Markdown source on the library's `TextView` with Next's token
/// colours, safe external link filtering, text selection, and localized
/// per-block Copy buttons.
pub fn markdown(
    id: impl Into<ElementId>,
    source: impl Into<SharedString>,
    labels: MarkdownLabels,
    copied_block: Option<usize>,
    on_copy_code: Option<CodeCopyHandler>,
    cx: &App,
) -> impl IntoElement {
    let dark = cx
        .try_global::<Settings>()
        .is_some_and(|settings| settings.active.dark);
    let theme = Theme::new(dark);
    let inline_code = StyleRefinement::default()
        .font_family(tokens::FONT_MONO[0])
        .rounded(px(tokens::RADIUS_XS));
    let blockquote = StyleRefinement::default()
        .border_color(theme.border)
        .text_color(theme.muted);

    let element_id: ElementId = id.into();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    element_id.hash(&mut hasher);
    let view_key = hasher.finish();

    TextView::markdown(element_id, source)
        .selectable(true)
        .style(text_view_style(dark))
        .inline_code_style(inline_code)
        .blockquote_style(blockquote)
        .text_sm()
        .text_color(theme.text)
        .link(|link, _| approved_url(link.url.as_str()).map(|_| link.clone()))
        .on_link_click(|url, _, _, cx| {
            if let Some(valid) = approved_url(url.as_str()) {
                cx.open_url(valid.as_str());
            }
        })
        .code_block_actions(move |block, _, cx| {
            let dark = cx
                .try_global::<Settings>()
                .is_some_and(|settings| settings.active.dark);
            let theme = Theme::new(dark);
            let block_key = block.span.map_or(0, |span| span.start);
            let is_copied = copied_block == Some(block_key);
            let label = if is_copied {
                labels.copied_code.clone()
            } else {
                labels.copy_code.clone()
            };
            let icon = if is_copied { "ph:check" } else { "ph:copy" };
            let code = block.code().to_string();
            let handler = on_copy_code.clone();
            let lang = block.lang().filter(|lang| !lang.trim().is_empty());

            div()
                .flex()
                .items_center()
                .gap(px(tokens::SPACE_LG))
                .when_some(lang, |row, lang| {
                    row.child(
                        div()
                            .text_size(px(tokens::TEXT_SIZE_MICRO))
                            .text_color(theme.muted)
                            .child(lang),
                    )
                })
                .child(
                    div()
                        .flex_none()
                        .debug_selector(|| "markdown-copy-code".to_owned())
                        .child(
                            crate::ui::IconButton::new(
                                SharedString::from(format!(
                                    "markdown-copy-code-{view_key}-{block_key}"
                                )),
                                icon,
                                label,
                            )
                            .size(px(tokens::CONTROL_HEIGHT_XS))
                            .icon_size(px(tokens::ICON_SIZE_XS))
                            .radius(px(tokens::RADIUS_SM))
                            .icon_color(theme.muted)
                            .hover_bg(theme.hover)
                            .hover_fg(theme.text)
                            .on_click(move |_: &ClickEvent, _, cx| {
                                if let Some(handler) = &handler {
                                    handler(block_key, code.clone(), cx);
                                } else {
                                    cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                                }
                            }),
                        ),
                )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{BorrowAppContext as _, Context, Render, TestAppContext, Window};
    use std::sync::Mutex;

    struct Host {
        source: SharedString,
        copied_block: Option<usize>,
        on_copy: Option<CodeCopyHandler>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let labels = MarkdownLabels {
                copy_code: "Copy code".into(),
                copied_code: "Copied".into(),
            };
            div().size_full().child(markdown(
                "test-md",
                self.source.clone(),
                labels,
                self.copied_block,
                self.on_copy.clone(),
                cx,
            ))
        }
    }

    #[test]
    fn approved_url_routes_only_safe_schemes_through_selection_helper() {
        assert_eq!(
            approved_url("https://example.org/guide")
                .as_ref()
                .map(url::Url::as_str),
            Some("https://example.org/guide")
        );
        assert_eq!(
            approved_url("http://example.org/page")
                .as_ref()
                .map(url::Url::as_str),
            Some("http://example.org/page")
        );
        assert_eq!(
            approved_url("mailto:reader@example.org")
                .as_ref()
                .map(url::Url::as_str),
            Some("mailto:reader@example.org")
        );
        assert!(approved_url("javascript:alert(1)").is_none());
        assert!(approved_url("file:///etc/passwd").is_none());
        assert!(approved_url("data:text/html,<script>alert(1)</script>").is_none());
    }

    #[gpui::test]
    fn markdown_renders_rich_blocks_and_safe_links_in_light_and_dark_themes(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let copied: Arc<Mutex<Vec<(usize, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = copied.clone();
        let source = SharedString::from(
            "# Heading\n\n\
             Paragraph with **bold**, `inline`, [safe](https://example.org) and [blocked](javascript:alert(1)).\n\n\
             - Bullet one\n\
             2. Numbered\n\n\
             > Quoted text\n\n\
             ```rust\nfn main() {}\n```\n",
        );
        let (_, visual) = cx.add_window_view(move |_, _| Host {
            source,
            copied_block: None,
            on_copy: Some(Arc::new(move |key, text, _| {
                sink.lock().unwrap().push((key, text));
            })),
        });

        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let copy_bounds = visual
            .debug_bounds("markdown-copy-code")
            .expect("code block copy button should render");
        visual.simulate_click(copy_bounds.center(), gpui::Modifiers::none());
        visual.run_until_parked();
        assert_eq!(
            copied
                .lock()
                .unwrap()
                .iter()
                .map(|(_, code)| code.trim())
                .collect::<Vec<_>>(),
            vec!["fn main() {}"]
        );

        visual.update(|_, cx| {
            cx.update_global::<Settings, _>(|settings, _| settings.active.dark = true);
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
    }

    #[gpui::test]
    fn code_block_copy_button_is_icon_only_and_keeps_fixed_bounds_on_toggle(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let copied_key: Arc<Mutex<Option<usize>>> = Arc::new(Mutex::new(None));
        let sink = copied_key.clone();
        let (host, visual) = cx.add_window_view(move |_, _| Host {
            source: SharedString::from("```rust\nlet answer = 42;\n```\n"),
            copied_block: None,
            on_copy: Some(Arc::new(move |key, _, _| {
                *sink.lock().unwrap() = Some(key);
            })),
        });

        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let before = visual
            .debug_bounds("markdown-copy-code")
            .expect("code block copy button should render");
        assert!(
            (f32::from(before.size.width) - tokens::CONTROL_HEIGHT_XS).abs() <= 0.5
                && (f32::from(before.size.height) - tokens::CONTROL_HEIGHT_XS).abs() <= 0.5,
            "code copy control should be fixed icon-only square, got {before:?}"
        );

        visual.simulate_click(before.center(), gpui::Modifiers::none());
        visual.run_until_parked();
        let key = copied_key
            .lock()
            .unwrap()
            .expect("clicking code copy should report block key");

        visual.update(|window, cx| {
            host.update(cx, |this, cx| {
                this.copied_block = Some(key);
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        let after = visual
            .debug_bounds("markdown-copy-code")
            .expect("copied button should remain rendered");
        assert_eq!(
            after, before,
            "toggling copy/check icon must not reflow the code block header"
        );
    }
}
