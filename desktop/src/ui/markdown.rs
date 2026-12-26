//! Markdown view wrapper (D32 / C3): `gpui_component::text::TextView` themed
//! with Stable's `AssistantMarkdown.vue` + `AssistantHighlightedCode.vue`
//! styling, safe external link routing via Track A's `selection::external_url`,
//! zero-dependency syntax highlighting ported from `highlightAssistantCode.ts`,
//! Stable-exact horizontal-rule tables, and dedicated code-block header rows
//! with always-visible language label and icon-only Copy button.

use crate::shell::{settings::Settings, theme::Theme};
use crate::ui::{bidi_text, mono_font, tokens};
use gpui::{
    AnyElement, App, Axis, ClickEvent, ClipboardItem, ElementId, FontStyle, FontWeight,
    HighlightStyle, InteractiveElement as _, IntoElement, ParentElement as _, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled as _, StyledText,
    UnderlineStyle, Window, div, prelude::FluentBuilder as _, px, relative, rems, rgba,
};
use gpui_component::{
    highlighter::HighlightTheme,
    scroll::{ScrollableElement as _, ScrollableMask},
    text::{MarkdownExtensions, MarkdownNode, TextView, TextViewStyle, markdown_ast},
};
use std::{
    hash::{Hash, Hasher},
    ops::Range,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodeTokenKind {
    Plain,
    Comment,
    Keyword,
    Literal,
    Number,
    Operator,
}

fn normalize_language(language: Option<&str>) -> String {
    let normalized = language.unwrap_or("").trim().to_ascii_lowercase();
    match normalized.as_str() {
        "bash" | "sh" | "zsh" => "shell".into(),
        "cjs" | "js" | "jsx" | "mjs" => "javascript".into(),
        "html" | "vue" | "xml" => "markup".into(),
        "py" => "python".into(),
        "rb" => "ruby".into(),
        "rs" => "rust".into(),
        "ts" | "tsx" => "typescript".into(),
        "yml" => "yaml".into(),
        _ => normalized,
    }
}

fn is_keyword(lang: &str, word: &str) -> bool {
    match lang {
        "javascript" => matches!(
            word,
            "async"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "debugger"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "export"
                | "extends"
                | "finally"
                | "for"
                | "from"
                | "function"
                | "get"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "instanceof"
                | "interface"
                | "let"
                | "new"
                | "of"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "return"
                | "set"
                | "static"
                | "super"
                | "switch"
                | "throw"
                | "try"
                | "typeof"
                | "undefined"
                | "var"
                | "void"
                | "while"
                | "with"
                | "yield"
                | "true"
                | "false"
                | "null"
        ),
        "typescript" => matches!(
            word,
            "abstract"
                | "any"
                | "as"
                | "asserts"
                | "async"
                | "await"
                | "bigint"
                | "boolean"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "constructor"
                | "continue"
                | "declare"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "export"
                | "extends"
                | "false"
                | "finally"
                | "for"
                | "from"
                | "function"
                | "get"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "infer"
                | "instanceof"
                | "interface"
                | "is"
                | "keyof"
                | "let"
                | "module"
                | "namespace"
                | "never"
                | "new"
                | "null"
                | "number"
                | "object"
                | "of"
                | "override"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "require"
                | "return"
                | "satisfies"
                | "set"
                | "static"
                | "string"
                | "super"
                | "switch"
                | "symbol"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "type"
                | "typeof"
                | "undefined"
                | "unique"
                | "unknown"
                | "var"
                | "void"
                | "while"
                | "with"
                | "yield"
        ),
        "python" => matches!(
            word,
            "and"
                | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "class"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "False"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "None"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "True"
                | "try"
                | "while"
                | "with"
                | "yield"
        ),
        "rust" => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "const"
                | "continue"
                | "crate"
                | "dyn"
                | "else"
                | "enum"
                | "extern"
                | "false"
                | "fn"
                | "for"
                | "if"
                | "impl"
                | "in"
                | "let"
                | "loop"
                | "match"
                | "mod"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "return"
                | "self"
                | "Self"
                | "static"
                | "struct"
                | "super"
                | "trait"
                | "true"
                | "type"
                | "unsafe"
                | "use"
                | "where"
                | "while"
        ),
        "shell" => matches!(
            word,
            "case"
                | "do"
                | "done"
                | "elif"
                | "else"
                | "esac"
                | "export"
                | "fi"
                | "for"
                | "function"
                | "if"
                | "in"
                | "local"
                | "readonly"
                | "return"
                | "set"
                | "then"
                | "unset"
                | "while"
        ),
        "ruby" => matches!(
            word,
            "alias"
                | "and"
                | "begin"
                | "break"
                | "case"
                | "class"
                | "def"
                | "defined"
                | "do"
                | "else"
                | "elsif"
                | "end"
                | "ensure"
                | "false"
                | "for"
                | "if"
                | "in"
                | "module"
                | "next"
                | "nil"
                | "not"
                | "or"
                | "redo"
                | "rescue"
                | "retry"
                | "return"
                | "self"
                | "super"
                | "then"
                | "true"
                | "undef"
                | "unless"
                | "until"
                | "when"
                | "while"
                | "yield"
        ),
        "css" => matches!(word, "and" | "important" | "not" | "only" | "or"),
        "json" => matches!(word, "true" | "false" | "null"),
        "yaml" => matches!(word, "true" | "false" | "null" | "yes" | "no"),
        "sql" => matches!(
            word.to_ascii_uppercase().as_str(),
            "SELECT"
                | "FROM"
                | "WHERE"
                | "JOIN"
                | "LEFT"
                | "RIGHT"
                | "INNER"
                | "ON"
                | "AS"
                | "AND"
                | "OR"
                | "NOT"
                | "NULL"
                | "INSERT"
                | "INTO"
                | "VALUES"
                | "UPDATE"
                | "SET"
                | "DELETE"
                | "CREATE"
                | "TABLE"
                | "ORDER"
                | "BY"
                | "GROUP"
                | "LIMIT"
        ),
        "go" => matches!(
            word,
            "break"
                | "case"
                | "chan"
                | "const"
                | "continue"
                | "default"
                | "defer"
                | "else"
                | "fallthrough"
                | "for"
                | "func"
                | "go"
                | "goto"
                | "if"
                | "import"
                | "interface"
                | "map"
                | "package"
                | "range"
                | "return"
                | "select"
                | "struct"
                | "switch"
                | "type"
                | "var"
                | "true"
                | "false"
                | "nil"
        ),
        _ => false,
    }
}

/// Zero-dependency syntax tokenizer ported directly from Stable's
/// `app/modules/agent-panel/utils/highlightAssistantCode.ts`.
pub(crate) fn tokenize_code(
    code: &str,
    language: Option<&str>,
) -> Vec<(Range<usize>, CodeTokenKind)> {
    let lang = normalize_language(language);
    let hash_comments = matches!(lang.as_str(), "python" | "ruby" | "shell" | "yaml");
    let markup = lang == "markup";
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut out: Vec<(Range<usize>, CodeTokenKind)> = Vec::new();
    let mut i = 0;

    while i < len {
        let rest = &code[i..];

        // Comments
        if markup && rest.starts_with("<!--") {
            let end = rest.find("-->").map_or(len, |pos| i + pos + 3);
            out.push((i..end, CodeTokenKind::Comment));
            i = end;
            continue;
        }
        if !markup && rest.starts_with("/*") {
            let end = rest[2..].find("*/").map_or(len, |pos| i + 2 + pos + 2);
            out.push((i..end, CodeTokenKind::Comment));
            i = end;
            continue;
        }
        if !markup && rest.starts_with("//") {
            let end = rest.find('\n').map_or(len, |pos| i + pos);
            out.push((i..end, CodeTokenKind::Comment));
            i = end;
            continue;
        }
        if !markup && hash_comments && bytes[i] == b'#' {
            let end = rest.find('\n').map_or(len, |pos| i + pos);
            out.push((i..end, CodeTokenKind::Comment));
            i = end;
            continue;
        }

        // String literals (", ', `)
        if matches!(bytes[i], b'"' | b'\'' | b'`') {
            let quote = bytes[i];
            let mut j = i + 1;
            let mut closed = false;
            while j < len {
                if bytes[j] == b'\\' && j + 1 < len {
                    // Advance past escape and following UTF-8 char.
                    let next_len = code[j + 1..].chars().next().map_or(1, char::len_utf8);
                    j += 1 + next_len;
                    continue;
                }
                if bytes[j] == quote {
                    j += 1;
                    closed = true;
                    break;
                }
                if bytes[j] == b'\n' && quote != b'`' {
                    break;
                }
                j += code[j..].chars().next().map_or(1, char::len_utf8);
            }
            if closed {
                out.push((i..j, CodeTokenKind::Literal));
                i = j;
                continue;
            }
        }

        // Numeric literals
        if bytes[i].is_ascii_digit() {
            let mut j = i;
            if bytes[i] == b'0'
                && i + 1 < len
                && matches!(bytes[i + 1], b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
            {
                j += 2;
                while j < len && (bytes[j].is_ascii_hexdigit() || bytes[j] == b'_') {
                    j += 1;
                }
            } else {
                while j < len && (bytes[j].is_ascii_digit() || bytes[j] == b'_') {
                    j += 1;
                }
                if j + 1 < len && bytes[j] == b'.' && bytes[j + 1].is_ascii_digit() {
                    j += 1;
                    while j < len && (bytes[j].is_ascii_digit() || bytes[j] == b'_') {
                        j += 1;
                    }
                }
                if j < len && matches!(bytes[j], b'e' | b'E') {
                    let mut exp = j + 1;
                    if exp < len && matches!(bytes[exp], b'+' | b'-') {
                        exp += 1;
                    }
                    if exp < len && bytes[exp].is_ascii_digit() {
                        j = exp;
                        while j < len && bytes[j].is_ascii_digit() {
                            j += 1;
                        }
                    }
                }
            }
            out.push((i..j, CodeTokenKind::Number));
            i = j;
            continue;
        }

        // Identifiers / keywords
        let ch = rest.chars().next().unwrap();
        if ch.is_alphabetic() || ch == '_' || ch == '$' {
            let mut j = i + ch.len_utf8();
            while j < len {
                let next = code[j..].chars().next().unwrap();
                if next.is_alphanumeric() || matches!(next, '_' | '$' | '-') {
                    j += next.len_utf8();
                } else {
                    break;
                }
            }
            let word = &code[i..j];
            let kind = if is_keyword(&lang, word) {
                CodeTokenKind::Keyword
            } else {
                CodeTokenKind::Plain
            };
            out.push((i..j, kind));
            i = j;
            continue;
        }

        // Punctuation / operators or plain characters
        let next = i + ch.len_utf8();
        let kind = if matches!(
            ch,
            '{' | '}'
                | '('
                | ')'
                | '['
                | ']'
                | '.'
                | ','
                | ':'
                | ';'
                | '+'
                | '*'
                | '/'
                | '%'
                | '&'
                | '|'
                | '^'
                | '~'
                | '!'
                | '?'
                | '<'
                | '>'
                | '='
                | '-'
        ) {
            CodeTokenKind::Operator
        } else {
            CodeTokenKind::Plain
        };
        out.push((i..next, kind));
        i = next;
    }

    out
}

fn code_highlights(
    code: &str,
    language: Option<&str>,
    theme: Theme,
    dark: bool,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let palette = crate::ui::contrast::palette(dark);
    let warning: gpui::Hsla = rgba(palette.warning).into();
    tokenize_code(code, language)
        .into_iter()
        .filter_map(|(range, kind)| {
            let color = match kind {
                CodeTokenKind::Keyword => theme.primary,
                CodeTokenKind::Literal => theme.success,
                CodeTokenKind::Number => warning,
                CodeTokenKind::Comment => theme.dimmed,
                CodeTokenKind::Plain | CodeTokenKind::Operator => return None,
            };
            Some((range, HighlightStyle::color(color)))
        })
        .collect()
}

const CODE_BLOCK_NODE: &str = "evb-code";
const TABLE_BLOCK_NODE: &str = "evb-table";
const HEADING_BLOCK_NODE: &str = "evb-heading";

#[derive(Clone, Debug)]
struct ParsedCodeBlock {
    code: SharedString,
    lang: Option<SharedString>,
    block_key: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CellAlign {
    Left,
    Center,
    Right,
}

/// What the marks around a stretch of text add up to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    code: bool,
    strike: bool,
    link: bool,
}

#[derive(Clone, Debug)]
struct ParsedInline {
    text: SharedString,
    /// In text order, side by side and covering the whole text, as
    /// [`StyledText::with_highlights`] needs: it adds up their lengths.
    runs: Vec<(Range<usize>, InlineStyle)>,
    links: Vec<(Range<usize>, SharedString)>,
}

#[derive(Clone, Debug)]
struct ParsedTable {
    align: Vec<CellAlign>,
    header: Vec<ParsedInline>,
    rows: Vec<Vec<ParsedInline>>,
    table_key: usize,
}

#[derive(Clone, Debug)]
struct ParsedHeading {
    depth: u8,
    inline: ParsedInline,
}

fn collect_inline(nodes: &[markdown_ast::Node], style: InlineStyle, inline: &mut InlineBuilder) {
    for node in nodes {
        match node {
            markdown_ast::Node::Text(t) => inline.push(&t.value, style),
            markdown_ast::Node::InlineCode(c) => {
                inline.push(
                    &c.value,
                    InlineStyle {
                        code: true,
                        ..style
                    },
                );
            }
            markdown_ast::Node::Strong(s) => {
                collect_inline(
                    &s.children,
                    InlineStyle {
                        bold: true,
                        ..style
                    },
                    inline,
                );
            }
            markdown_ast::Node::Emphasis(e) => {
                let style = InlineStyle {
                    italic: true,
                    ..style
                };
                collect_inline(&e.children, style, inline);
            }
            markdown_ast::Node::Delete(d) => {
                let style = InlineStyle {
                    strike: true,
                    ..style
                };
                collect_inline(&d.children, style, inline);
            }
            markdown_ast::Node::Link(l) => {
                let approved = approved_url(&l.url).map(|url| SharedString::from(url.to_string()));
                let start = inline.text.len();
                let link = style.link || approved.is_some();
                collect_inline(&l.children, InlineStyle { link, ..style }, inline);
                let end = inline.text.len();
                if let Some(url) = approved
                    && end > start
                {
                    inline.links.push((start..end, url));
                }
            }
            markdown_ast::Node::Image(img) => inline.push(&img.alt, style),
            markdown_ast::Node::Break(_) => inline.push("\n", style),
            markdown_ast::Node::Html(h) => inline.push(&h.value, style),
            _ => {
                if let Some(children) = node.children() {
                    collect_inline(children, style, inline);
                }
            }
        }
    }
}

#[derive(Default)]
struct InlineBuilder {
    text: String,
    runs: Vec<(Range<usize>, InlineStyle)>,
    links: Vec<(Range<usize>, SharedString)>,
}

impl InlineBuilder {
    fn push(&mut self, text: &str, style: InlineStyle) {
        if !text.is_empty() {
            let start = self.text.len();
            self.text.push_str(text);
            self.runs.push((start..self.text.len(), style));
        }
    }
}

fn parse_inline(nodes: &[markdown_ast::Node]) -> ParsedInline {
    let mut inline = InlineBuilder::default();
    collect_inline(nodes, InlineStyle::default(), &mut inline);
    ParsedInline {
        text: SharedString::from(inline.text),
        runs: inline.runs,
        links: inline.links,
    }
}

fn styled_inline(inline: &ParsedInline, theme: Theme, dark: bool, base_bold: bool) -> AnyElement {
    let palette = crate::ui::contrast::palette(dark);
    let code_bg: gpui::Hsla = rgba(palette.bg_accented).into();
    let highlights: Vec<(Range<usize>, HighlightStyle)> = inline
        .runs
        .iter()
        .map(|(range, style)| {
            let highlight = HighlightStyle {
                color: style.link.then_some(theme.primary),
                font_weight: (style.bold || base_bold).then_some(FontWeight::SEMIBOLD),
                font_style: style.italic.then_some(FontStyle::Italic),
                background_color: style.code.then_some(code_bg),
                underline: style.link.then_some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(theme.primary),
                    wavy: false,
                }),
                strikethrough: style.strike.then_some(gpui::StrikethroughStyle {
                    thickness: px(1.0),
                    color: Some(theme.muted),
                }),
                ..Default::default()
            };
            (range.clone(), highlight)
        })
        .collect();
    if bidi_text::has_rtl(&inline.text) {
        let mut el = bidi_text::BidiText::new(inline.text.clone()).with_highlights(highlights);
        if !inline.links.is_empty() {
            el = el.with_links(inline.links.clone(), |url, _, cx| {
                if let Some(valid) = approved_url(url.as_str()) {
                    cx.open_url(valid.as_str());
                }
            });
        }
        return el.selectable().into_any_element();
    }
    StyledText::new(inline.text.clone())
        .with_highlights(highlights)
        .into_any_element()
}

fn parse_custom_block(
    node: &markdown_ast::Node,
    cx: &gpui_component::text::MarkdownParseContext<'_>,
) -> Option<MarkdownNode> {
    match node {
        markdown_ast::Node::Code(code) => {
            let block_key = code
                .position
                .as_ref()
                .map_or(0, |pos| pos.start.offset)
                .saturating_add(cx.offset());
            let lang = code
                .lang
                .as_deref()
                .and_then(|raw| raw.split_whitespace().next())
                .filter(|s| !s.is_empty())
                .map(|s| SharedString::from(s.to_owned()));
            let raw_md = cx
                .node_source(node)
                .map_or_else(|| code.value.clone(), str::to_owned);
            let parsed = ParsedCodeBlock {
                code: SharedString::from(code.value.clone()),
                lang,
                block_key,
            };
            Some(
                MarkdownNode::new(CODE_BLOCK_NODE, parsed)
                    .text(code.value.clone())
                    .markdown(raw_md),
            )
        }
        markdown_ast::Node::Table(table) => {
            let table_key = table
                .position
                .as_ref()
                .map_or(0, |pos| pos.start.offset)
                .saturating_add(cx.offset());
            let align: Vec<CellAlign> = table
                .align
                .iter()
                .map(|kind| match kind {
                    markdown_ast::AlignKind::Center => CellAlign::Center,
                    markdown_ast::AlignKind::Right => CellAlign::Right,
                    markdown_ast::AlignKind::Left | markdown_ast::AlignKind::None => {
                        CellAlign::Left
                    }
                })
                .collect();
            let mut rows_iter = table.children.iter().filter_map(|child| match child {
                markdown_ast::Node::TableRow(row) => Some(
                    row.children
                        .iter()
                        .map(|cell| match cell {
                            markdown_ast::Node::TableCell(tc) => parse_inline(&tc.children),
                            _ => ParsedInline {
                                text: SharedString::default(),
                                runs: Vec::new(),
                                links: Vec::new(),
                            },
                        })
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            });
            let header = rows_iter.next().unwrap_or_default();
            let rows: Vec<Vec<ParsedInline>> = rows_iter.collect();
            let mut plain = String::new();
            for row in std::iter::once(&header).chain(rows.iter()) {
                if !plain.is_empty() {
                    plain.push('\n');
                }
                for (ix, cell) in row.iter().enumerate() {
                    if ix > 0 {
                        plain.push('\t');
                    }
                    plain.push_str(&cell.text);
                }
            }
            let raw_md = cx
                .node_source(node)
                .map_or_else(|| plain.clone(), str::to_owned);
            let parsed = ParsedTable {
                align,
                header,
                rows,
                table_key,
            };
            Some(
                MarkdownNode::new(TABLE_BLOCK_NODE, parsed)
                    .text(plain)
                    .markdown(raw_md),
            )
        }
        markdown_ast::Node::Heading(heading) => {
            let inline = parse_inline(&heading.children);
            let raw_md = cx
                .node_source(node)
                .map_or_else(|| inline.text.to_string(), str::to_owned);
            let text = inline.text.clone();
            let parsed = ParsedHeading {
                depth: heading.depth,
                inline,
            };
            Some(
                MarkdownNode::new(HEADING_BLOCK_NODE, parsed)
                    .text(text)
                    .markdown(raw_md),
            )
        }
        _ => None,
    }
}

fn render_code_block(
    data: &ParsedCodeBlock,
    view_key: u64,
    labels: &MarkdownLabels,
    copied_block: Option<usize>,
    on_copy_code: Option<&CodeCopyHandler>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let dark = cx
        .try_global::<Settings>()
        .is_some_and(|settings| settings.active.dark);
    let theme = Theme::new(dark);
    let palette = crate::ui::contrast::palette(dark);
    let mono = mono_font(cx);

    let block_key = data.block_key;
    let is_copied = copied_block == Some(block_key);
    let label = if is_copied {
        labels.copied_code.clone()
    } else {
        labels.copy_code.clone()
    };
    let icon = if is_copied { "ph:check" } else { "ph:copy" };
    let code_for_copy = data.code.to_string();
    let handler = on_copy_code.cloned();

    let scroll_handle = window
        .use_keyed_state(
            ("md-code-scroll", view_key ^ (block_key as u64)),
            cx,
            |_, _| ScrollHandle::default(),
        )
        .read(cx)
        .clone();

    let highlights = code_highlights(&data.code, data.lang.as_deref(), theme, dark);

    let header = div()
        .debug_selector(|| "markdown-code-header".to_owned())
        .flex()
        .items_center()
        .justify_between()
        .w_full()
        .min_h(px(tokens::CONTROL_HEIGHT_XS))
        .px(px(tokens::SPACE_3XL))
        .pt(px(tokens::SPACE_XS))
        .child(
            div()
                .debug_selector(|| "markdown-code-lang".to_owned())
                .pl(px(tokens::SPACE_SM))
                .text_size(crate::ui::scaled(tokens::TEXT_SIZE_MICRO))
                .text_color(theme.muted)
                .child(data.lang.clone().unwrap_or_default()),
        )
        .child(
            div()
                .flex_none()
                .debug_selector(|| "markdown-copy-code".to_owned())
                .child(
                    crate::ui::IconButton::new(
                        SharedString::from(format!("markdown-copy-code-{view_key}-{block_key}")),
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
                            handler(block_key, code_for_copy.clone(), cx);
                        } else {
                            cx.write_to_clipboard(ClipboardItem::new_string(code_for_copy.clone()));
                        }
                    }),
                ),
        );

    let body_scroll = div()
        .debug_selector(|| "markdown-code-body".to_owned())
        .relative()
        .w_full()
        .min_w_0()
        .child(
            div()
                .id(SharedString::from(format!(
                    "markdown-code-pre-{view_key}-{block_key}"
                )))
                .w_full()
                .min_w_0()
                .overflow_x_hidden()
                .track_scroll(&scroll_handle)
                .flex()
                .child(
                    div()
                        .flex_grow(1.0)
                        .px(px(tokens::SPACE_9XL))
                        .pt(px(tokens::SPACE_SM))
                        .pb(px(tokens::SPACE_12XL))
                        .font_family(mono)
                        .text_size(crate::ui::scaled(tokens::TEXT_SIZE_BODY_SM))
                        .line_height(relative(tokens::LINE_HEIGHT_BODY))
                        .text_color(theme.text)
                        .whitespace_nowrap()
                        .child(StyledText::new(data.code.clone()).with_highlights(highlights)),
                ),
        )
        .child(
            ScrollableMask::new(Axis::Horizontal, &scroll_handle).id(SharedString::from(format!(
                "markdown-code-mask-{view_key}-{block_key}"
            ))),
        )
        .horizontal_scrollbar(&scroll_handle);

    div()
        .debug_selector(|| "markdown-code-block".to_owned())
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .rounded(px(tokens::RADIUS_2XL))
        .border_1()
        .border_color(theme.border)
        .bg(rgba(palette.bg_muted))
        .overflow_hidden()
        .child(header)
        .child(body_scroll)
}

fn render_table_block(
    data: &ParsedTable,
    view_key: u64,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let dark = cx
        .try_global::<Settings>()
        .is_some_and(|settings| settings.active.dark);
    let theme = Theme::new(dark);
    let header_rule = theme.dimmed.opacity(0.55);
    let col_count = data
        .header
        .len()
        .max(data.rows.iter().map(Vec::len).max().unwrap_or(0));

    let scroll_handle = window
        .use_keyed_state(
            ("md-table-scroll", view_key ^ (data.table_key as u64)),
            cx,
            |_, _| ScrollHandle::default(),
        )
        .read(cx)
        .clone();

    let render_cell = |col_ix: usize, cell: Option<&ParsedInline>, is_header: bool| {
        let align = data.align.get(col_ix).copied().unwrap_or(CellAlign::Left);
        let pl_px = if col_ix == 0 { 0.0 } else { tokens::SPACE_9XL };
        let pr_px = if col_ix + 1 >= col_count {
            0.0
        } else {
            tokens::SPACE_9XL
        };
        let mut box_el = div()
            .flex()
            .flex_1()
            .min_w(px(64.0))
            .py(px(tokens::SPACE_LG))
            .pl(px(pl_px))
            .pr(px(pr_px))
            .items_start()
            .when(align == CellAlign::Center, |d| d.justify_center())
            .when(align == CellAlign::Right, |d| d.justify_end());
        if let Some(inline) = cell {
            box_el = box_el.child(
                div()
                    .min_w_0()
                    .whitespace_normal()
                    .child(styled_inline(inline, theme, dark, is_header)),
            );
        }
        box_el
    };

    let mut table_rows = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .text_size(crate::ui::scaled(tokens::TEXT_SIZE_BODY_SM))
        .line_height(relative(tokens::LINE_HEIGHT_BODY))
        .text_color(theme.text);

    if !data.header.is_empty() {
        let mut head_row = div()
            .debug_selector(|| "markdown-table-header".to_owned())
            .flex()
            .flex_row()
            .w_full()
            .min_w_0()
            .border_b_1()
            .border_color(header_rule)
            .font_weight(FontWeight::SEMIBOLD);
        for col_ix in 0..col_count {
            head_row = head_row.child(render_cell(col_ix, data.header.get(col_ix), true));
        }
        table_rows = table_rows.child(head_row);
    }

    for (row_ix, row) in data.rows.iter().enumerate() {
        let mut body_row = div()
            .id(SharedString::from(format!(
                "markdown-table-row-{view_key}-{}-{row_ix}",
                data.table_key
            )))
            .flex()
            .flex_row()
            .w_full()
            .min_w_0()
            .border_b_1()
            .border_color(theme.border);
        for col_ix in 0..col_count {
            body_row = body_row.child(render_cell(col_ix, row.get(col_ix), false));
        }
        table_rows = table_rows.child(body_row);
    }

    div()
        .debug_selector(|| "markdown-table".to_owned())
        .relative()
        .w_full()
        .min_w_0()
        .child(
            div()
                .id(SharedString::from(format!(
                    "markdown-table-scroll-{view_key}-{}",
                    data.table_key
                )))
                .w_full()
                .min_w_0()
                .overflow_x_hidden()
                .track_scroll(&scroll_handle)
                .child(table_rows),
        )
        .child(
            ScrollableMask::new(Axis::Horizontal, &scroll_handle).id(SharedString::from(format!(
                "markdown-table-mask-{view_key}-{}",
                data.table_key
            ))),
        )
        .horizontal_scrollbar(&scroll_handle)
}

fn render_heading_block(data: &ParsedHeading, cx: &App) -> impl IntoElement {
    let dark = cx
        .try_global::<Settings>()
        .is_some_and(|settings| settings.active.dark);
    let theme = Theme::new(dark);
    let size = match data.depth {
        1 => tokens::TEXT_SIZE_TITLE_LG,
        2 => tokens::TEXT_SIZE_TITLE_MD,
        _ => tokens::TEXT_SIZE_BODY,
    };
    div()
        .debug_selector(|| format!("markdown-heading-h{}", data.depth))
        .w_full()
        .min_w_0()
        .pt(px(tokens::SPACE_15XL))
        .text_size(crate::ui::scaled(size))
        .line_height(relative(tokens::LINE_HEIGHT_SNUG))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.text)
        .whitespace_normal()
        .child(styled_inline(&data.inline, theme, dark, true))
}

fn text_view_style(dark: bool, scale: f32, mono: &'static str) -> TextViewStyle {
    let theme = Theme::new(dark);
    let palette = crate::ui::contrast::palette(dark);
    let code_block = StyleRefinement::default()
        .rounded(px(tokens::RADIUS_2XL))
        .border_1()
        .border_color(theme.border)
        .bg(rgba(palette.bg_muted))
        .font_family(mono)
        .text_size(crate::ui::scaled(tokens::TEXT_SIZE_BODY_SM));
    TextViewStyle {
        paragraph_gap: rems(tokens::SPACE_7XL / tokens::FONT_SIZE_BASE),
        heading_base_font_size: px(tokens::TEXT_SIZE_BODY * scale),
        highlight_theme: if super::contrast::is_dark(dark) {
            HighlightTheme::default_dark()
        } else {
            HighlightTheme::default_light()
        },
        code_block,
        inline_code: HighlightStyle {
            background_color: Some(rgba(palette.bg_accented).into()),
            ..Default::default()
        },
        is_dark: super::contrast::is_dark(dark),
        ..TextViewStyle::default()
    }
}

/// Renders Markdown source on `TextView` with Stable's `AssistantMarkdown.vue`
/// tokens, syntax-highlighted code blocks with dedicated header rows,
/// horizontal-rule tables, darker inline code pills, safe external link
/// filtering, and text selection.
pub fn markdown(
    id: impl Into<ElementId>,
    source: impl Into<SharedString>,
    labels: MarkdownLabels,
    copied_block: Option<usize>,
    on_copy_code: Option<CodeCopyHandler>,
    cx: &App,
) -> impl IntoElement {
    let (dark, scale) = cx
        .try_global::<Settings>()
        .map_or((false, 1.0), |settings| {
            (settings.active.dark, settings.active.scale())
        });
    let theme = Theme::new(dark);
    let palette = crate::ui::contrast::palette(dark);
    let mono = mono_font(cx);

    let inline_code = StyleRefinement::default()
        .font_family(mono)
        .text_size(crate::ui::scaled(tokens::TEXT_SIZE_BODY_SM))
        .bg(rgba(palette.bg_accented))
        .rounded(px(tokens::RADIUS_XS))
        .px(px(tokens::SPACE_SM));
    let blockquote = StyleRefinement::default()
        .border_color(theme.border)
        .text_color(theme.muted);

    let element_id: ElementId = id.into();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    element_id.hash(&mut hasher);
    let view_key = hasher.finish();

    let extensions = MarkdownExtensions::default()
        .raw_html(false)
        .block_parser(parse_custom_block)
        .block_renderer(CODE_BLOCK_NODE, move |node, window, cx| {
            let Some(data) = node.data::<ParsedCodeBlock>() else {
                return div().into_any_element();
            };
            render_code_block(
                data,
                view_key,
                &labels,
                copied_block,
                on_copy_code.as_ref(),
                window,
                cx,
            )
            .into_any_element()
        })
        .block_renderer(TABLE_BLOCK_NODE, move |node, window, cx| {
            let Some(data) = node.data::<ParsedTable>() else {
                return div().into_any_element();
            };
            render_table_block(data, view_key, window, cx).into_any_element()
        })
        .block_renderer(HEADING_BLOCK_NODE, move |node, _, cx| {
            let Some(data) = node.data::<ParsedHeading>() else {
                return div().into_any_element();
            };
            render_heading_block(data, cx).into_any_element()
        })
        .parser_revision(2);

    let native = |id: ElementId, text: SharedString| {
        TextView::markdown(id, text)
            .selectable(true)
            .markdown_extensions(extensions.clone())
            .style(text_view_style(dark, scale, mono))
            .inline_code_style(inline_code.clone())
            .blockquote_style(blockquote.clone())
            .text_size(crate::ui::scaled(tokens::TEXT_SIZE_BODY))
            .line_height(relative(tokens::LINE_HEIGHT_BODY))
            .text_color(theme.text)
            .link(|link, _| approved_url(link.url.as_str()).map(|_| link.clone()))
            .on_link_click(|url, _, _, cx| {
                if let Some(valid) = approved_url(url.as_str()) {
                    cx.open_url(valid.as_str());
                }
            })
            .into_any_element()
    };

    // A custom TextView block is an atomic selection. Keep its selection
    // participant and a selectable RTL paragraph as siblings instead.
    let source: SharedString = source.into();
    let paragraphs = rtl_paragraphs(&source);
    if paragraphs.is_empty() {
        return native(element_id, source);
    }
    let mut column = div()
        .id(element_id)
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .text_size(crate::ui::scaled(tokens::TEXT_SIZE_BODY))
        .line_height(relative(tokens::LINE_HEIGHT_BODY))
        .text_color(theme.text)
        .gap(px(tokens::SPACE_SM));
    let mut start = 0;
    for (range, inline) in paragraphs {
        let before = source[start..range.start].trim_end();
        if !before.trim().is_empty() {
            column = column.child(native(("markdown", start).into(), before.to_owned().into()));
        }
        column = column.child(
            div()
                .id(("rtl", range.start))
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .child(styled_inline(&inline, theme, dark, false)),
        );
        start = range.end;
    }
    let after = source[start..].trim_start_matches(['\r', '\n']);
    if !after.is_empty() {
        column = column.child(native(("markdown", start).into(), after.to_owned().into()));
    }
    column.into_any_element()
}

fn rtl_paragraphs(source: &str) -> Vec<(Range<usize>, ParsedInline)> {
    use markdown_ast::Node;
    if !bidi_text::has_rtl(source) {
        return vec![];
    }
    let Ok(Node::Root(root)) = markdown::to_mdast(source, &markdown::ParseOptions::gfm()) else {
        return vec![];
    };
    // Keep document-scoped definitions, footnotes and complex embedded
    // content in the original view, which owns their reference resolution.
    if root
        .children
        .iter()
        .any(|node| matches!(node, Node::Definition(_) | Node::FootnoteDefinition(_)))
    {
        return vec![];
    }
    root.children
        .into_iter()
        .filter_map(|node| {
            let Node::Paragraph(p) = node else {
                return None;
            };
            let pos = p.position?;
            let range = pos.start.offset..pos.end.offset;
            if !bidi_text::has_rtl(&source[range.clone()]) {
                return None;
            }
            let inline = parse_inline(&p.children);
            bidi_text::has_rtl(&inline.text).then_some((range, inline))
        })
        .collect()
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

    #[test]
    fn tokenizer_highlights_keywords_numbers_strings_and_comments_without_crates() {
        let code = "const pages = [1, 2]; // count\nexport function countPages(list: number[]) { return \"ok\"; }";
        let tokens = tokenize_code(code, Some("ts"));
        let kinds = |needle: &str| {
            let start = code.find(needle).unwrap();
            let end = start + needle.len();
            tokens
                .iter()
                .find(|(range, _)| range.start == start && range.end == end)
                .map(|(_, kind)| *kind)
        };
        assert_eq!(kinds("const"), Some(CodeTokenKind::Keyword));
        assert_eq!(kinds("1"), Some(CodeTokenKind::Number));
        assert_eq!(kinds("// count"), Some(CodeTokenKind::Comment));
        assert_eq!(kinds("export"), Some(CodeTokenKind::Keyword));
        assert_eq!(kinds("function"), Some(CodeTokenKind::Keyword));
        assert_eq!(kinds("number"), Some(CodeTokenKind::Keyword));
        assert_eq!(kinds("return"), Some(CodeTokenKind::Keyword));
        assert_eq!(kinds("\"ok\""), Some(CodeTokenKind::Literal));
    }

    /// Marks inside marks once gave the text code lengths that did not add up,
    /// so it cut inside a letter and the app ended. This platform's own text
    /// system draws these cells: the test harness's does not cut the text.
    #[test]
    fn table_cells_with_marks_inside_marks_draw() {
        use gpui::AppContext as _;

        let cells = [
            "**`dpi`** \u{2014} разрешение страницы",
            "**[Отчёт](https://example.org)** о доходах за год",
            "**Цена *брутто*** за штуку товара",
            "~~**Ω *β***~~ γ δ `ж` 日本語",
        ];
        let rows: String = cells.iter().map(|cell| format!("| {cell} |\n")).collect();
        let source = SharedString::from(format!("| **`A`** \u{2014} имя |\n| --- |\n{rows}"));
        let mut cx = gpui::HeadlessAppContext::new(crate::field::test_text_system());
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let window = cx
            .open_window(gpui::size(px(800.), px(600.)), |_, cx| {
                cx.new(|_| Host {
                    source,
                    copied_block: None,
                    on_copy: None,
                })
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
    }

    #[test]
    fn inline_marks_add_up_in_text_order() {
        let mut inline = InlineBuilder::default();
        let tree = markdown_ast::Node::Strong(markdown_ast::Strong {
            children: vec![
                markdown_ast::Node::Text(markdown_ast::Text {
                    value: "Ω ".into(),
                    position: None,
                }),
                markdown_ast::Node::InlineCode(markdown_ast::InlineCode {
                    value: "β".into(),
                    position: None,
                }),
            ],
            position: None,
        });
        collect_inline(&[tree], InlineStyle::default(), &mut inline);
        inline.push(" γ", InlineStyle::default());
        let bold = InlineStyle {
            bold: true,
            ..InlineStyle::default()
        };
        assert_eq!(
            inline.runs,
            [
                (0..3, bold),
                (3..5, InlineStyle { code: true, ..bold }),
                (5..8, InlineStyle::default()),
            ]
        );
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
             | Page | Marker | Status |\n\
             | --- | --- | --- |\n\
             | 1 | PAGE 1 | Ready |\n\n\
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
        let header = visual
            .debug_bounds("markdown-code-header")
            .expect("code block header row should render");
        let body = visual
            .debug_bounds("markdown-code-body")
            .expect("code block body should render");
        let lang = visual
            .debug_bounds("markdown-code-lang")
            .expect("code block language label should render");
        let copy_bounds = visual
            .debug_bounds("markdown-copy-code")
            .expect("code block copy button should render");
        // Header row sits cleanly above code body; language sits on the left, copy on the right.
        assert!(
            f32::from(header.bottom()) <= f32::from(body.top()) + 1.0,
            "code header must sit above code body: header={header:?} body={body:?}"
        );
        assert!(
            f32::from(lang.left()) < f32::from(copy_bounds.left()),
            "language label must sit on the left of the header row: lang={lang:?} copy={copy_bounds:?}"
        );
        assert!(
            visual.debug_bounds("markdown-table").is_some()
                && visual.debug_bounds("markdown-table-header").is_some(),
            "markdown table and header row should render"
        );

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

    #[test]
    fn rtl_markdown_keeps_hard_breaks_links_and_reference_resolution() {
        let paragraphs = rtl_paragraphs("שלום  \n[עולם 123](https://example.org)");
        assert_eq!(paragraphs[0].1.text.as_str(), "שלום\nעולם 123");
        assert_eq!(paragraphs[0].1.links[0].1.as_str(), "https://example.org/");
        assert!(rtl_paragraphs("[שלום][ref]\n\n[ref]: https://example.org").is_empty());
    }

    #[test]
    fn rtl_markdown_answer_renders_wrapped_rows_in_reading_order() {
        use gpui::AppContext as _;

        let source = SharedString::from(
            "الأول الثاني الثالث الرابع الخامس السادس السابع الثامن التاسع العاشر الأخير",
        );
        let mut cx = gpui::HeadlessAppContext::new(crate::field::test_text_system());
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            crate::field::install(cx);
        });
        let window = cx
            .open_window(gpui::size(px(140.), px(400.)), |_, cx| {
                cx.new(|_| Host {
                    source,
                    copied_block: None,
                    on_copy: None,
                })
            })
            .unwrap();
        cx.run_until_parked();
        let (_, lines) = bidi_text::capture_painted_lines(|| {
            cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        });
        assert!(
            lines.len() >= 3,
            "expected at least 3 wrapped rows in narrow Arabic markdown view, got {lines:#?}"
        );
        for pair in lines.windows(2) {
            assert!(
                pair[0].y < pair[1].y,
                "markdown rows must advance top-to-bottom: {lines:#?}"
            );
        }
        assert!(
            lines[0].text.contains("الأول"),
            "row 0 (smallest y) must hold the first Arabic word: {lines:#?}"
        );
        assert!(
            lines.last().unwrap().text.contains("الأخير"),
            "last row (largest y) must hold the last Arabic word: {lines:#?}"
        );
    }
}
