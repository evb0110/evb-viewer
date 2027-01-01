//! The annotations panel (ED-38): the predecessor's comments list
//! (`PdfAnnotationCommentsList.vue`) in the sidebar's Annotations tab.
//!
//! Live annotations are ordered by page, creation time, then PDF reference or annotation ID
//! (`compareAnnotationCommentSummaries`). Each row shows its kind, page, colour
//! chip, shape style preview (for shapes without text), text, marked words, author, formatted
//! timestamp, replies, and search-match highlights. Edits keep the list's scroll
//! position while changing the filter resets it to the top.
use super::{
    Viewer,
    controls::Choice,
    export::annotations::{TakeOut, TakenOut},
    tab::Panel,
};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::{
    history::annotations::{Entity, Kind},
    pilot_edit::{InventoryOmission, geometry::Rect, kinds},
    selection::layer::Remark,
    shell::{
        catalog::Strings,
        commands::Action,
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::{self, TooltipExt as _, tokens},
};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, Focusable, FontWeight, HighlightStyle, ListAlignment,
    ListState, MouseDownEvent, Pixels, Role, StrikethroughStyle, StyledText, TextStyleRefinement,
    UnderlineStyle, canvas, div, list, prelude::*, px,
};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ops::Range,
    rc::Rc,
};

type RowFocusMap = Rc<RefCell<HashMap<String, (gpui::FocusHandle, gpui::FocusHandle)>>>;

/// Shape style metadata rendered when a shape annotation has no comment text.
#[derive(Clone, Debug, PartialEq)]
struct ShapeStyle {
    stroke_color: Option<[u8; 3]>,
    fill_color: Option<[u8; 3]>,
    stroke_width_tenths: Option<u32>,
    opacity_hundredths: u8,
}

impl ShapeStyle {
    fn label(&self, strings: &Strings) -> String {
        if let Some(tenths) = self.stroke_width_tenths {
            let formatted = if tenths.is_multiple_of(10) {
                format!("{}", tenths / 10)
            } else {
                format!("{}.{}", tenths / 10, tenths % 10)
            };
            format!("{} {formatted} pt", strings.text("annotations.stroke"))
        } else if self.fill_color.is_some() {
            strings.text("annotationProperties.fill").to_owned()
        } else {
            strings.text("annotations.stroke").to_owned()
        }
    }
}

/// One row of the panel, read from its annotation.
#[derive(Clone)]
struct Row {
    id: String,
    page: u32,
    kind: &'static str,
    color: Option<[u8; 3]>,
    shape_style: Option<ShapeStyle>,
    text: String,
    marks_text: bool,
    /// The words of the page under a text mark, once they are read.
    words: String,
    author: String,
    created_at_ms: i64,
    display_ms: Option<i64>,
    sort_key: String,
    /// Author and text. The text of a reply begins with its review status.
    replies: Vec<(String, String)>,
    deletable: bool,
}

/// One preparation per document, file revision, edit generation, filter and language.
/// Selection is painted by the row renderer and leaves scroll and layout intact.
pub(super) struct NoteList {
    base: super::marked_words::Base,
    query: String,
    language: usize,
    pub(super) drafts_changed: bool,
    /// The marked words the rows were prepared with.
    words: Option<super::marked_words::Key>,
    /// Total live annotations (including any uncommitted sticky draft) before filtering.
    total: usize,
    rows: Rc<Vec<Row>>,
    focuses: RowFocusMap,
    state: ListState,
}

impl Row {
    /// Whether it says something outside the document. A drawing without a note does not.
    fn can_be_taken_out(&self) -> bool {
        self.marks_text || !self.text.is_empty() || !self.replies.is_empty()
    }

    // Selection only changes the paint. Keep it out of the list's layout key
    // so a press on a scrolled row doesn't jump back to the top.
    fn selected(&self, selection: Option<&str>) -> bool {
        selection == Some(self.id.as_str())
    }

    fn decorate_preview(&self, style: &mut TextStyleRefinement, text_color: gpui::Hsla) {
        let color = self
            .color
            .map(|[r, g, b]| gpui::Hsla::from(gpui::rgb(u32::from_be_bytes([0, r, g, b]))));
        match self.kind {
            "annotations.highlightLabel" => {
                style.background_color = Some(color.unwrap_or(text_color).opacity(0.45));
            }
            "annotations.underlineLabel" | "annotations.squiggleLabel" => {
                style.underline = Some(UnderlineStyle {
                    color,
                    thickness: px(1.),
                    wavy: self.kind == "annotations.squiggleLabel",
                });
            }
            "annotations.strikeOutLabel" => {
                style.strikethrough = Some(StrikethroughStyle {
                    color,
                    thickness: px(1.),
                });
            }
            _ => {}
        }
    }

    /// The card is one action. Its painted text and replies are not
    /// separate accessibility nodes, including the lines hidden by clamping.
    fn accessible_name(&self, heading: &str, time_label: &str) -> String {
        let mut name = heading.to_owned();
        for part in [
            self.text.as_str(),
            self.words.as_str(),
            self.author.as_str(),
            time_label,
        ]
        .into_iter()
        .chain(
            self.replies
                .iter()
                .flat_map(|(author, text)| [author.as_str(), text.as_str()]),
        )
        .filter(|part| !part.is_empty())
        {
            name.push_str(" · ");
            name.push_str(part);
        }
        name
    }
}

/// Parses an annotation timestamp stored as epoch ms/s, ISO-8601, or PDF `D:YYYYMMDDHHmmSS`.
fn parse_timestamp_ms(value: &Value) -> Option<i64> {
    if let Some(num) = value
        .as_i64()
        .or_else(|| value.as_f64().map(|n| n.round() as i64))
        .or_else(|| value.as_str()?.trim().parse::<i64>().ok())
    {
        return (num > 0).then(|| {
            if num < 100_000_000_000 {
                num * 1000
            } else {
                num
            }
        });
    }
    // The engine returns epoch milliseconds. Older drafts can carry ISO or PDF dates.
    let raw = value.as_str()?.trim();
    let iso = if let Some(pdf) = raw.strip_prefix("D:") {
        let n = pdf.bytes().take_while(u8::is_ascii_digit).count();
        if !matches!(n, 8 | 10 | 12 | 14) {
            return None;
        }
        let digits = format!("{:0<14}", &pdf[..n]);
        let offset = pdf[n..].replace('\'', "");
        format!(
            "{}-{}-{}T{}:{}:{}{}",
            &digits[..4],
            &digits[4..6],
            &digits[6..8],
            &digits[8..10],
            &digits[10..12],
            &digits[12..],
            offset
        )
    } else if raw.len() == 10 {
        format!("{raw}T00:00:00")
    } else {
        raw.to_owned()
    };
    let zoned = iso.parse::<jiff::Timestamp>().ok();
    let read = zoned.or_else(|| format!("{iso}Z").parse().ok())?;
    // Early Next saves used the epoch as the writer's missing modification date.
    if read == jiff::Timestamp::UNIX_EPOCH {
        return None;
    }
    match zoned {
        Some(instant) => Some(instant.as_millisecond()),
        None => crate::local_time::as_written(read.as_millisecond()),
    }
}

fn created_timestamp_ms(entity: &Entity) -> Option<i64> {
    ["createdAt", "creationDate", "created", "date"]
        .into_iter()
        .find_map(|key| entity.fields.get(key).and_then(parse_timestamp_ms))
}

pub(super) fn display_timestamp_ms(entity: &Entity) -> Option<i64> {
    ["modifiedAt", "M", "updatedAt"]
        .into_iter()
        .find_map(|key| entity.fields.get(key).and_then(parse_timestamp_ms))
        .or_else(|| created_timestamp_ms(entity))
}

pub(super) fn time_label(ms: Option<i64>, strings: &Strings) -> Option<String> {
    ms.and_then(crate::local_time::local_datetime)
        .map(|time| crate::local_time::format(time, strings.language))
}

/// Announces non-zero filtered annotation counts politely while keeping unfiltered
/// and zero-match counters quiet (zero matches already have a status empty state).
fn notes_count_voice(filtered: bool, count: usize) -> Voice {
    if filtered && count > 0 {
        Voice::Status
    } else {
        Voice::Quiet
    }
}

/// Case-insensitive byte ranges in `text` matching `query` (for `StyledText` highlights).
pub(crate) fn match_byte_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() || text.is_empty() {
        return Vec::new();
    }
    // Lowercase the whole string as the filter does. A final Σ becomes ς
    // in context, with the same UTF-8 length as σ. Per-character lengths
    // still map expansions such as İ to the original byte span.
    let lowered = text.to_lowercase();
    let mut map = Vec::with_capacity(lowered.len());
    for (orig_start, ch) in text.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        for low in ch.to_lowercase() {
            map.extend(std::iter::repeat_n((orig_start, orig_end), low.len_utf8()));
        }
    }
    let mut ranges = Vec::new();
    let mut offset = 0;
    while let Some(pos) = lowered[offset..].find(&needle) {
        let start = offset + pos;
        let end = start + needle.len();
        if let (Some(&(orig_start, _)), Some(&(_, orig_end))) =
            (map.get(start), map.get(end.saturating_sub(1)))
            && orig_start < orig_end
            && orig_end <= text.len()
        {
            ranges.push(orig_start..orig_end);
        }
        offset = end;
    }
    ranges
}

fn search_highlights(
    text: &str,
    query: &str,
    highlight: HighlightStyle,
) -> Vec<(Range<usize>, HighlightStyle)> {
    match_byte_ranges(text, query)
        .into_iter()
        .map(|range| (range, highlight))
        .collect()
}

fn highlighted_text(text: String, query: &str, highlight: HighlightStyle) -> AnyElement {
    let runs = search_highlights(&text, query, highlight);
    if runs.is_empty() {
        return text.into_any_element();
    }
    StyledText::new(text)
        .with_highlights(runs)
        .into_any_element()
}

fn highlighted_wrapped_text(
    text: String,
    query: &str,
    highlight: HighlightStyle,
    max_lines: Option<usize>,
) -> AnyElement {
    if !crate::ui::bidi_text::has_rtl(&text) {
        return highlighted_text(text, query, highlight);
    }
    let runs = search_highlights(&text, query, highlight);
    let mut bidi = crate::ui::bidi_text::BidiText::new(text).with_highlights(runs);
    if let Some(lines) = max_lines {
        bidi = bidi.max_lines(lines);
    }
    bidi.into_any_element()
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
        Kind::TextBox => "annotations.text",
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

fn shape_style(entity: &Entity, text: &str) -> Option<ShapeStyle> {
    if entity.kind != Kind::Shape || !text.is_empty() {
        return None;
    }
    let stroke_color = kinds::rgb(entity.fields.get("strokeColor"));
    let fill_color = kinds::rgb(entity.fields.get("fill"));
    let stroke_width_tenths = entity
        .fields
        .get("strokeWidth")
        .and_then(Value::as_f64)
        .filter(|w| w.is_finite() && *w >= 0.0)
        .map(|w| (w * 10.0).round() as u32);
    if stroke_color.is_none() && fill_color.is_none() && stroke_width_tenths.is_none() {
        return None;
    }
    let opacity_hundredths = entity
        .fields
        .get("opacity")
        .and_then(Value::as_f64)
        .filter(|o| o.is_finite())
        .map_or(100, |o| (o.clamp(0.0, 1.0) * 100.0).round() as u8);
    Some(ShapeStyle {
        stroke_color,
        fill_color,
        stroke_width_tenths,
        opacity_hundredths,
    })
}

/// The status another program gave an annotation with a reply (`replyDisplayText`).
fn reply_status(model: &str, state: &str, strings: &Strings) -> String {
    let key = match (model, state) {
        ("Review", "Accepted") => "annotations.replyStatus.accepted",
        ("Review", "Rejected") => "annotations.replyStatus.rejected",
        ("Review", "Cancelled") => "annotations.replyStatus.cancelled",
        ("Review", "Completed") => "annotations.replyStatus.completed",
        ("Review", "None") => "annotations.replyStatus.none",
        ("Marked", "Marked") => "annotations.replyStatus.marked",
        ("Marked", "Unmarked") => "annotations.replyStatus.unmarked",
        _ => return state.to_owned(),
    };
    strings.text(key).to_owned()
}

fn row(entity: &Entity, strings: &Strings) -> Row {
    let field_text = |key: &str| {
        entity
            .fields
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    // Undo can restore the thread before Save assigns the parent a new PDF object.
    let replies = entity
        .fields
        .get("replies")
        .filter(|_| {
            entity.identity.pdf_ref.is_some()
                || matches!(entity.kind, Kind::Note | Kind::TextMarkup)
                    && entity
                        .fields
                        .get("recoveryData")
                        .is_some_and(Value::is_string)
        })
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
                    let status = reply_status(&part("stateModel"), &part("state"), strings);
                    let text = [status, part("contents")]
                        .into_iter()
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n");
                    let mut author = part("author");
                    if author.is_empty() {
                        author = strings.text("annotations.unknownAuthor").to_owned();
                    }
                    (author, text)
                })
                .filter(|(_, text)| !text.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let text = match entity.kind {
        Kind::TextBox => field_text("text"),
        _ => field_text("contents"),
    };
    let created_at_ms = created_timestamp_ms(entity).unwrap_or(0).max(0);
    let shape_style = shape_style(entity, &text);
    Row {
        id: entity.identity.id.clone(),
        page: entity.page_index + 1,
        kind: kind_label(entity),
        color: kinds::rgb(entity.fields.get(if entity.kind == Kind::Shape {
            "strokeColor"
        } else {
            "color"
        })),
        shape_style,
        text,
        marks_text: entity.kind == Kind::TextMarkup,
        words: String::new(),
        author: entity.author.clone().unwrap_or_default().trim().to_owned(),
        created_at_ms,
        display_ms: display_timestamp_ms(entity),
        sort_key: entity
            .identity
            .pdf_ref
            .as_ref()
            .unwrap_or(&entity.identity.id)
            .clone(),
        replies,
        deletable: entity.fields.get("readOnly") != Some(&Value::Bool(true)),
    }
}

/// Where an annotation starts on its page: the first line of a text mark, the bounds of any other.
fn first_line(entity: &Entity) -> Option<Rect> {
    if entity.kind != Kind::TextMarkup {
        return kinds::bounds(entity);
    }
    let lines: Vec<Rect> = serde_json::from_value(entity.fields.get("quadPoints")?.clone()).ok()?;
    lines.into_iter().min_by(|a, b| a.top.total_cmp(&b.top))
}

/// Stable's summaries have no sortIndex. For saved annotations the key is
/// the PDF reference as text, so e.g. "10 0 R" sorts before "4 0 R".
fn compare_rows(a: &Row, b: &Row) -> std::cmp::Ordering {
    (a.page, a.created_at_ms, &a.sort_key).cmp(&(b.page, b.created_at_ms, &b.sort_key))
}

/// Whether `row` matches the lowercased `query` (`matchesCommentQuery`).
fn matches(row: &Row, query: &str, kind: &str, strings: &Strings) -> bool {
    if query.is_empty() {
        return true;
    }
    let has = |text: &str| text.to_lowercase().contains(query);
    let page = row.page.to_string();
    let shape_matches = row
        .shape_style
        .as_ref()
        .is_some_and(|style| has(&style.label(strings)));
    has(&row.text)
        || has(&row.words)
        || shape_matches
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

impl super::Document {
    /// The annotations over the shown pages as a screen reader reads them, worded as in the list.
    /// The page reads its text boxes itself.
    pub(super) fn remarks(&self, strings: &Strings, focused: Option<&str>) -> Vec<Remark> {
        let Some(edits) = &self.edits else {
            return Vec::new();
        };
        self.text
            .placed_pages()
            .flat_map(|number| edits.on_page(number as u32 - 1))
            .filter(|entity| entity.kind != Kind::TextBox)
            .filter_map(|entity| {
                let number = entity.page_index as usize + 1;
                let page = *self.pages.get(entity.page_index as usize)?;
                let row = row(entity, strings);
                let mut heading = strings.text(row.kind).to_owned();
                if entity.kind == Kind::TextMarkup {
                    let lines: Vec<Rect> =
                        serde_json::from_value(entity.fields.get("quadPoints")?.clone()).ok()?;
                    let lines: Vec<_> = lines
                        .into_iter()
                        .filter_map(|line| line.pdf(page).ok())
                        .collect();
                    let words = self.text.words_in(number, &lines);
                    if !words.is_empty() {
                        heading = format!("{heading} · {words}");
                    }
                }
                Some(Remark {
                    page: number,
                    role: match entity.kind {
                        Kind::Note => Role::Button,
                        Kind::TextMarkup => Role::Mark,
                        _ => Role::Image,
                    },
                    name: row.accessible_name(&heading, ""),
                    rect: kinds::bounds(entity)?.pdf(page).ok()?,
                    focused: focused == Some(row.id.as_str()),
                    id: row.id,
                })
            })
            .collect()
    }
}

/// Compact one-based page list for the incomplete-inventory notice (e.g. `2, 4–6`).
fn format_unreadable_pages(pages: &[u32], compact: bool) -> String {
    let mut sorted: Vec<u32> = pages.iter().map(|page| page.saturating_add(1)).collect();
    sorted.sort_unstable();
    sorted.dedup();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < sorted.len() {
        let start = sorted[i];
        let mut end = start;
        while i + 1 < sorted.len() && sorted[i + 1] == end.saturating_add(1) {
            i += 1;
            end = sorted[i];
        }
        runs.push(if start == end {
            start.to_string()
        } else {
            format!("{start}\u{2013}{end}")
        });
        i += 1;
    }
    if compact && runs.len() > 8 {
        return format!("{} … ({})", runs[..8].join(", "), sorted.len());
    }
    runs.join(", ")
}

pub(super) fn unreadable_pages_detail(pages: &[u32], strings: &Strings, compact: bool) -> String {
    if pages.is_empty() {
        return strings
            .text("annotations.inventoryIncompleteUnreadablePages")
            .to_owned();
    }
    let key = if pages.len() == 1 {
        "annotations.inventoryIncompleteUnreadablePageAt"
    } else {
        "annotations.inventoryIncompleteUnreadablePagesAt"
    };
    let formatted = format_unreadable_pages(pages, compact);
    strings
        .text(key)
        .replace("{pages}", &format!("\u{2068}{formatted}\u{2069}"))
}

impl super::tab::Sidebar {
    pub(super) fn notes_filter(
        &mut self,
        cx: &mut Context<Viewer>,
    ) -> gpui::Entity<ui::SearchField> {
        self.notes_query
            .get_or_insert_with(|| {
                let label = cx
                    .global::<Settings>()
                    .active
                    .strings
                    .text("annotations.searchAnnotations")
                    .to_owned();
                let filter = ui::SearchField::new("", label, cx);
                cx.subscribe(&filter, |_, _, _: &ui::SearchChanged, cx| cx.notify())
                    .detach();
                filter
            })
            .clone()
    }
}

impl Viewer {
    /// The ordered annotation rows filtered by the query.
    fn note_rows(
        &mut self,
        query: &str,
        cx: &gpui::App,
    ) -> Option<(Rc<Vec<Row>>, RowFocusMap, ListState)> {
        let base = self.marked_words_base()?;
        let edits = self.document.as_ref()?.edits.as_ref()?;
        let strings = &cx.global::<Settings>().active.strings;
        let language = strings.language;
        let sidebar = self.tab.sidebar.as_mut()?;
        let same_document = sidebar
            .notes
            .as_ref()
            .filter(|list| list.base.document == base.document);
        let previous = same_document.filter(|list| list.query == query);
        if let Some(list) = previous
            && list.base == base
            && list.language == language
            && !list.drafts_changed
            && list.words.as_ref() == sidebar.marked_words.shown_key()
        {
            return Some((list.rows.clone(), list.focuses.clone(), list.state.clone()));
        }
        let drafts: HashMap<_, _> = self
            .editor
            .snapshots(cx)
            .filter(|d| d.sticky_note())
            .map(|d| (d.id().to_owned(), d))
            .collect();
        let words = sidebar.marked_words.shown();
        let mut total = 0usize;
        let mut rows: Vec<Row> = edits
            .live()
            .map(|entity| {
                let mut row = row(entity, strings);
                if let Some(words) = words.and_then(|words| words.get_for(entity, base)) {
                    words.clone_into(&mut row.words);
                }
                if let Some(d) = drafts.get(&entity.identity.id) {
                    row.text = d.text.trim().to_owned();
                }
                row
            })
            .chain(
                drafts
                    .values()
                    .filter(|d| edits.get(d.id()).is_none())
                    .map(|d| {
                        let mut item = row(d.annotation(), strings);
                        item.text = d.text.trim().to_owned();
                        item
                    }),
            )
            .inspect(|_| total += 1)
            .filter(|row| matches(row, query, strings.text(row.kind), strings))
            .collect();
        rows.sort_by(compare_rows);
        let state = ListState::new(rows.len(), ListAlignment::Top, px(200.));
        if let Some(list) = previous
            && !rows.is_empty()
        {
            let mut scroll = list.state.logical_scroll_top();
            scroll.item_ix = scroll.item_ix.min(rows.len() - 1);
            state.scroll_to(scroll);
        }
        // Reuse existing focus handles keyed by annotation id so edits to other
        // annotations, query changes, or language switches never drop focus, and
        // allocate handles lazily only when a row is first drawn.

        let focuses = match same_document {
            Some(list) => {
                list.focuses
                    .borrow_mut()
                    .retain(|id, _| edits.get(id).is_some() || drafts.contains_key(id));
                list.focuses.clone()
            }
            None => Rc::new(RefCell::new(HashMap::new())),
        };
        let rows = Rc::new(rows);
        sidebar.notes = Some(NoteList {
            base,
            query: query.to_owned(),
            language,
            drafts_changed: false,
            words: sidebar.marked_words.shown_key().copied(),
            total,
            rows: rows.clone(),
            focuses: focuses.clone(),
            state: state.clone(),
        });
        self.clear_note_bounds();
        Some((rows, focuses, state))
    }

    /// Whether the Annotations panel currently has a non-empty text filter.
    pub(super) fn annotations_filter_active(&mut self, cx: &mut Context<Self>) -> bool {
        self.tab.sidebar.as_mut().is_some_and(|sidebar| {
            let filter = sidebar.notes_filter(cx);
            !filter.read(cx).text(cx).trim().is_empty()
        })
    }

    /// The annotations the list shows that say something outside the document.
    pub(super) fn annotations_to_take_out(&mut self, cx: &mut Context<Self>) -> Vec<TakenOut> {
        let Some(sidebar) = self.tab.sidebar.as_mut() else {
            return Vec::new();
        };
        let query = sidebar.notes_filter(cx).read(cx).text(cx);
        let query = query.trim().to_lowercase();
        let Some((rows, _, _)) = self.note_rows(&query, cx) else {
            return Vec::new();
        };
        let Some(document) = self.document.as_ref() else {
            return Vec::new();
        };
        let edits = document.edits.as_ref();
        rows.iter()
            .filter(|row| row.can_be_taken_out())
            .map(|row| TakenOut {
                id: row.id.clone(),
                page: row.page,
                printed: document.labels.label(row.page as usize),
                start: edits
                    .and_then(|edits| edits.get(&row.id))
                    .and_then(first_line),
                marks_text: row.marks_text,
                note: row.text.clone(),
                replies: row.replies.clone(),
            })
            .collect()
    }

    /// Entries for the Annotations panel's single `"…"` menu: mode settings,
    /// copy/save annotations, and whiteboard page insertion.
    pub(super) fn annotations_more_entries(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Vec<ui::MenuEntry<Choice>> {
        self.read_marked_words(cx);
        let taken_count = self.annotations_to_take_out(cx).len();
        let filtered = self.annotations_filter_active(cx);
        let filter_reading = self.filter_gaps(filtered).is_none();
        let nothing_to_take = self.exporting()
            || self.reopening()
            || self
                .shared()
                .is_none_or(|shared| shared.read(cx).importing_annotations())
            || filter_reading
            || taken_count == 0;
        let keeps_every_tool = self.keep_every_tool(cx);
        let is_whiteboard = self.is_whiteboard(cx);
        let can_edit = self.editable() && !self.visual_busy_shown(cx);
        let target = self.document.as_ref().map(|doc| doc.id);
        let active = &cx.global::<Settings>().active;
        let strings = active.strings.clone();
        let keep_active_checked = active.annotation_keep_active || keeps_every_tool;
        let keep_active_disabled = !self.can_toggle_keep_tool_active(cx);
        let pen_tablet_checked = active.pen_tablet_mode;
        let copy = if filter_reading {
            strings.text("common.loading").to_owned()
        } else if filtered
            || self
                .shared()
                .is_some_and(|doc| doc.read(cx).inventory().is_some_and(|read| !read.complete))
        {
            strings.count("annotations.copyShown", taken_count)
        } else {
            strings.text("annotations.copyAll").to_owned()
        };

        let mut entries: Vec<ui::MenuEntry<Choice>> = vec![
            ui::MenuItem::new(
                Choice::ToggleKeepToolActive,
                strings.text("annotations.keepActive"),
            )
            .checked(keep_active_checked)
            .disabled(keep_active_disabled)
            .into(),
            ui::MenuItem::new(
                Choice::Command {
                    action: Action::PenTabletMode,
                    target,
                    origin: crate::shell::commands::Origin::Menu,
                    pages: None,
                },
                strings.text("annotations.penTabletMode"),
            )
            .shortcut(Action::PenTabletMode.hint())
            .checked(pen_tablet_checked)
            .into(),
            ui::MenuEntry::Separator,
            ui::MenuItem::new(Choice::TakeOut(TakeOut::Copy), copy)
                .disabled(nothing_to_take)
                .into(),
            ui::MenuItem::new(
                Choice::TakeOut(TakeOut::Text),
                strings.text("annotations.saveAsText"),
            )
            .disabled(nothing_to_take)
            .into(),
            ui::MenuItem::new(
                Choice::TakeOut(TakeOut::Word),
                strings.text("annotations.saveAsWord"),
            )
            .disabled(nothing_to_take)
            .into(),
        ];
        if is_whiteboard {
            entries.push(ui::MenuEntry::Separator);
            entries.push(
                ui::MenuItem::new(
                    Choice::Command {
                        action: Action::AddWhiteboardPage,
                        target,
                        origin: crate::shell::commands::Origin::Menu,
                        pages: None,
                    },
                    strings.text("annotations.addWhiteboardPage"),
                )
                .disabled(!can_edit)
                .into(),
            );
        }
        entries
    }

    /// Opens the Annotations panel's `"…"` menu under its header button.
    pub(super) fn open_annotations_more_menu(
        &mut self,
        below: Bounds<Pixels>,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let entries = self.annotations_more_entries(cx);
        let label = cx
            .global::<Settings>()
            .active
            .strings
            .text("annotations.moreOptions")
            .to_owned();
        self.open_menu(
            label,
            entries,
            ui::MenuAnchor::BelowEnd(below),
            tokens::CONTEXT_MENU_PREFERRED_WIDTH,
            window,
            cx,
        );
        self.controls.menu_trigger = Some("annotations-more");
    }

    /// Activates an annotation list row, committing any other open note first.
    pub(super) fn activate_note_row(
        &mut self,
        id: String,
        open_editor: bool,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor.editing() {
            let same =
                self.editor.raise_card(&id) || self.editor.editing_label() == Some(id.as_str());
            if same {
                self.focus_note(&id, window, cx);
                self.editor.select(Some(id));
                if let Some(focus) = self.editor.draft_focus(cx) {
                    window.focus(&focus, cx);
                }
                cx.notify();
                return;
            }
            self.after_note(window, cx, move |viewer, window, cx| {
                if viewer.focus_note(&id, window, cx) && open_editor {
                    viewer.edit_selected(window, cx);
                }
            });
            return;
        }
        if self.focus_note(&id, window, cx) && open_editor {
            self.edit_selected(window, cx);
        }
    }

    /// A row's press: the view goes to the annotation's page, with the annotation in view, and selects it.
    /// Returns false, and changes nothing, when the annotation is gone.
    pub(super) fn focus_note(
        &mut self,
        id: &str,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(entity) = self
            .document
            .as_ref()
            .and_then(|doc| doc.edits.as_ref())
            .and_then(|edits| edits.get(id))
        else {
            return false;
        };
        let page = entity.page_index as usize + 1;
        let place = crate::pilot_edit::Place {
            page: entity.page_index,
            bounds: kinds::bounds(entity),
        };
        self.input("annotation-row", json!({"page": page}));
        self.focus_place(&place, cx);
        // Opening the tools here would move the row between the two clicks.
        self.editor.select(Some(id.to_owned()));
        // The keys that act on a selection (Delete, the arrows) go to the document.
        window.focus(&self.focus, cx);
        self.record(json!({"event":"annotation-focused","page":page}));
        cx.notify();
        true
    }

    pub(super) fn clear_note_bounds(&mut self) {
        if !self.note_bounds.is_empty() {
            self.note_bounds.clear();
            self.rested = false;
        }
    }

    fn delete_note(&mut self, id: &str, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let neighbor_id = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|sidebar| sidebar.notes.as_ref())
            .and_then(|list| {
                let pos = list.rows.iter().position(|row| row.id == id)?;
                list.rows
                    .get(pos + 1)
                    .or_else(|| pos.checked_sub(1).and_then(|prev| list.rows.get(prev)))
                    .map(|row| row.id.clone())
            });
        let row_had_focus = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|sidebar| sidebar.notes.as_ref())
            .and_then(|list| list.focuses.borrow().get(id).cloned())
            .is_some_and(|(row_focus, delete_focus)| {
                row_focus.contains_focused(window, cx) || delete_focus.is_focused(window)
            });
        if self.editor.raise_card(id) && self.editor.sticky_draft().is_some() {
            self.delete_open_note(window, cx);
        } else {
            self.editor.select(Some(id.to_owned()));
            self.delete_annotation(cx);
        }
        let still_present = self
            .editor
            .sticky_draft()
            .is_some_and(|draft| draft.id() == id)
            || self
                .document
                .as_ref()
                .and_then(|doc| doc.edits.as_ref())
                .is_some_and(|edits| edits.get(id).is_some());
        if still_present {
            return;
        }
        if row_had_focus {
            if let Some(next_id) = neighbor_id {
                let next_focus = self
                    .tab
                    .sidebar
                    .as_ref()
                    .and_then(|sidebar| sidebar.notes.as_ref())
                    .map(|list| {
                        list.focuses
                            .borrow_mut()
                            .entry(next_id)
                            .or_insert_with(|| {
                                (
                                    cx.focus_handle().tab_stop(true),
                                    cx.focus_handle().tab_stop(true),
                                )
                            })
                            .0
                            .clone()
                    });
                if let Some(handle) = next_focus {
                    window.focus(&handle, cx);
                    return;
                }
            }
            if let Some(sidebar) = self.tab.sidebar.as_mut() {
                let filter_focus = sidebar.notes_filter(cx).focus_handle(cx);
                window.focus(&filter_focus, cx);
            }
        }
    }

    /// The Annotations tab's body: its filter and the rows.
    pub(super) fn notes_element(
        &mut self,
        column: ui::panel::Column,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let dark = active.dark;
        let scale = active.scale();
        let theme = Theme::new(dark);
        let highlight = crate::ui::contrast::search_match(dark);
        let strings = active.strings.clone();
        let Some(sidebar) = self.tab.sidebar.as_mut() else {
            return div().into_any_element();
        };
        let field = sidebar.notes_filter(cx);
        let normalized_query = field.read(cx).text(cx).trim().to_lowercase();
        self.read_marked_words(cx);
        let rows = self.note_rows(&normalized_query, cx);
        let count = rows.as_ref().map_or(0, |(rows, _, _)| rows.len());
        let total = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|sidebar| sidebar.notes.as_ref())
            .map_or(count, |list| list.total);
        let filtered = !normalized_query.is_empty();
        let filter_gaps = self.filter_gaps(filtered);
        let filter_reading = filter_gaps.is_none();
        let count_text = if filter_reading {
            strings.text("common.loading").to_owned()
        } else if filtered && total > 0 {
            strings
                .text("annotations.filteredCount")
                .replace("{shown}", &strings.format_uint(count as u64))
                .replace("{total}", &strings.format_uint(total as u64))
        } else {
            format!("({})", strings.format_uint(count as u64))
        };
        let count_voice = if filter_reading {
            Voice::Status
        } else {
            notes_count_voice(filtered, count)
        };
        let count_id = if count_voice == Voice::Status {
            "notes-count-filtered"
        } else {
            "notes-count"
        };
        let header = column
            .toolbar(&theme)
            .pt(px(tokens::SPACE_SM * scale))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "notes-filter-slot".into())
                    .child(
                        ui::search_field(
                            &field,
                            "notes-filter",
                            strings.text("sidebar.searchAnnotations").to_owned(),
                            strings.text("search.clearSearchLabel").to_owned(),
                            cx,
                        )
                        .icon(None),
                    ),
            )
            .child(
                div()
                    .id(count_id)
                    .message(count_voice, count_text.clone())
                    .flex_none()
                    .whitespace_nowrap()
                    .text_size(px(tokens::TEXT_SIZE_META * scale))
                    .text_color(theme.muted)
                    .child(count_text),
            );
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(header);
        let Some(shared) = self.shared().cloned() else {
            self.clear_note_bounds();
            return panel.into_any_element();
        };
        let (doc_id, generation, loading) = {
            let doc = shared.read(cx);
            (doc.key, doc.generation, doc.importing_annotations())
        };
        if loading {
            self.notes_import.begin((doc_id, generation, true), cx);
        } else {
            self.notes_import.set_ready((doc_id, generation, false), ());
        }
        let show_loading = self.notes_import.waiting_shown();
        let inventory = shared.read(cx).inventory().filter(|inv| !inv.complete);
        if show_loading {
            let cancel = shared.clone();
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .id("notes-loading")
                            .message(Voice::Status, strings.text("common.loading").to_owned())
                            .flex_1()
                            .text_size(ui::font_px(cx, tokens::FONT_SIZE_SM))
                            .text_color(theme.muted)
                            .child(strings.text("common.loading").to_owned()),
                    )
                    .child(
                        ui::IconButton::new(
                            "notes-cancel",
                            "ph:x",
                            strings.text("common.cancel").to_owned(),
                        )
                        .on_click(move |_, _, cx| {
                            cancel.update(cx, |doc, cx| doc.cancel_import(cx))
                        }),
                    ),
            );
        }
        if let Some(inv) = inventory {
            let capped = inv.omissions.contains(&InventoryOmission::RecordCap);
            let unreadable = inv.omissions.contains(&InventoryOmission::UnreadablePages);
            let detail = |compact| {
                let mut message = Vec::new();
                if unreadable {
                    message.push(unreadable_pages_detail(
                        &inv.unreadable_pages,
                        &strings,
                        compact,
                    ));
                }
                if capped {
                    message.push(format!(
                        "{} ({}/{})",
                        strings.text("annotations.inventoryIncompleteScanLimit"),
                        crate::pilot_edit::MAX_ANNOTATION_RECORDS,
                        inv.total_records
                    ));
                }
                if message.is_empty() {
                    let key = if inv.omissions.contains(&InventoryOmission::Cancelled) {
                        "annotations.replyStatus.cancelled"
                    } else {
                        "annotations.inventoryIncompleteDocumentParseFailure"
                    };
                    return strings.text(key).to_owned();
                }
                message.join(" ")
            };
            panel = panel.child(
                div()
                    .id("notes-inventory-incomplete")
                    .flex()
                    .gap_1p5()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.elevated)
                    .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                    .child(
                        gpui::svg()
                            .path("ph:warning-circle")
                            .flex_none()
                            .size(px(16.))
                            .text_color(theme.warning),
                    )
                    .child(
                        div()
                            .id("notes-inventory-incomplete-text")
                            .message(
                                Voice::Status,
                                format!(
                                    "{} · {}",
                                    strings.text("annotations.inventoryIncompleteTitle"),
                                    detail(false)
                                ),
                            )
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div().font_weight(FontWeight::SEMIBOLD).child(
                                    strings
                                        .text("annotations.inventoryIncompleteTitle")
                                        .to_owned(),
                                ),
                            )
                            .child(div().text_color(theme.muted).child(detail(true))),
                    )
                    .when(!capped && !unreadable, |d| {
                        d.child(
                            ui::IconButton::new(
                                "notes-retry",
                                "ph:arrows-clockwise",
                                strings.text("common.retry").to_owned(),
                            )
                            .on_click(move |_, _, cx| shared.update(cx, |doc, cx| doc.import(cx))),
                        )
                    }),
            );
        }
        let detail = filter_gaps.unwrap_or_default().notes(&strings).join(" ");
        if !detail.is_empty() {
            panel = panel.child(
                div()
                    .id("notes-filter-incomplete")
                    .message(Voice::Status, detail.clone())
                    .p_2()
                    .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                    .text_color(theme.warning)
                    .child(detail),
            );
        }
        let Some((rows, focuses, state)) = rows else {
            self.clear_note_bounds();
            return panel.into_any_element();
        };
        if rows.is_empty() {
            self.clear_note_bounds();
            if loading || inventory.is_some() || filter_reading {
                return panel.into_any_element();
            }
            let title = if filtered {
                "annotations.noMatchingAnnotations"
            } else {
                "annotations.noAnnotationsFound"
            };
            // Tight spacing: the whole hint fits above Tool defaults in a short window.
            return panel
                .gap_0()
                .child(
                    div()
                        .id("notes-empty-scroll")
                        .debug_selector(|| "notes-empty-scroll".into())
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(
                            div()
                                .id("notes-empty")
                                .debug_selector(|| "notes-empty".into())
                                .relative()
                                .flex()
                                .flex_col()
                                .gap(px(tokens::SPACE_SM * scale))
                                .pl(px((tokens::SIDEBAR_ROW_PADDING_INLINE
                                    + tokens::TOOLBAR_ICON_SIZE
                                    + tokens::SPACE_3XL)
                                    * scale))
                                .pr(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
                                .pt(px(tokens::SPACE_SM * scale))
                                .text_size(ui::font_px(cx, tokens::FONT_SIZE_SM))
                                .child(
                                    gpui::svg()
                                        .path("ph:note")
                                        .absolute()
                                        .left(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
                                        .top(px(tokens::SPACE_SM * scale))
                                        .size(px(tokens::TOOLBAR_ICON_SIZE * scale))
                                        .text_color(theme.primary),
                                )
                                .child(
                                    div()
                                        .id("notes-empty-title")
                                        .message(Voice::Status, strings.text(title).to_owned())
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(strings.text(title).to_owned()),
                                )
                                .when(!filtered, |d| {
                                    d.child(div().text_color(theme.muted).child(
                                        strings.text("annotations.noAnnotationsHint").to_owned(),
                                    ))
                                })
                                .when(filtered, |d| {
                                    d.child(
                                        div()
                                            .id("notes-clear-search")
                                            .role(Role::Button)
                                            .aria_label(
                                                strings.text("search.clearSearchLabel").to_owned(),
                                            )
                                            .keyboard_control(theme)
                                            .rounded_md()
                                            .border_1()
                                            .border_color(theme.border)
                                            .px_2()
                                            .py_1()
                                            .child(
                                                strings.text("search.clearSearchLabel").to_owned(),
                                            )
                                            .on_click(move |_, window, cx| {
                                                field
                                                    .update(cx, |field, cx| field.clear(window, cx))
                                            }),
                                    )
                                }),
                        ),
                )
                .into_any_element();
        }
        let selection = self.editor.selected().map(str::to_owned);
        let entity = cx.entity();
        let page_word = strings.text("annotations.page").to_owned();
        let delete_label = strings.text("annotations.delete").to_owned();
        let query_for_rows = normalized_query;
        let listed = list(state, move |ix, window, cx| {
            let Some(row) = rows.get(ix) else {
                return div().into_any_element();
            };
            let kind = strings.text(row.kind).to_owned();
            let selected = row.selected(selection.as_deref());
            let (row_focus, delete_focus) = focuses
                .borrow_mut()
                .entry(row.id.clone())
                .or_insert_with(|| {
                    (
                        cx.focus_handle().tab_stop(true),
                        cx.focus_handle().tab_stop(true),
                    )
                })
                .clone();
            let keyboard_focused =
                row_focus.contains_focused(window, cx) || delete_focus.is_focused(window);
            let reveal_delete = selected || keyboard_focused;
            let row_group: gpui::SharedString = format!("note-row-group-{}", row.id).into();
            let page = format!("{page_word} {}", row.page);
            let mut heading = format!("{page} · {kind}");
            let id = row.id.clone();
            let (focus_id, delete_id, key_delete_id, bounds_id) =
                (id.clone(), id.clone(), id.clone(), id.clone());
            let reply_count = row.replies.len();
            let focus_entity = entity.clone();
            let delete_entity = entity.clone();
            let key_delete_entity = entity.clone();
            let bounds_entity = entity.clone();
            let delete = row.deletable.then(|| {
                let btn = crate::ui::IconButton::new(
                    (gpui::ElementId::from("note-delete"), id.clone()),
                    "ph:trash",
                    format!("{delete_label} · {heading}"),
                )
                .size(px(tokens::SIDEBAR_ACTION_SIZE))
                .icon_size(px(tokens::ICON_SIZE_XS))
                .icon_color(theme.muted)
                .states(theme.row)
                .focus_handle(delete_focus)
                .on_remove(move |_: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    delete_entity.update(cx, |viewer, cx| {
                        viewer.delete_note(&delete_id, window, cx);
                    });
                });
                div()
                    .id((gpui::ElementId::from("note-delete-slot"), id.clone()))
                    .flex_none()
                    .size(px(tokens::SIDEBAR_ACTION_SIZE))
                    .when(!reveal_delete, |slot| {
                        slot.opacity(0.0)
                            .group_hover(row_group.clone(), |s| s.opacity(1.0))
                    })
                    .child(btn)
            });
            let chip = row.color.map(|[r, g, b]| {
                div()
                    .flex_none()
                    .size(px(tokens::ICON_SIZE_XS))
                    .rounded(px(tokens::RADIUS_XS))
                    .border_1()
                    .border_color(theme.border)
                    .bg(gpui::rgb(u32::from_be_bytes([0, r, g, b])))
            });
            let selected_mark = selected.then(|| {
                div()
                    .debug_selector(|| "note-selected-mark".into())
                    .flex()
                    .items_center()
                    .flex_none()
                    .child(
                        gpui::svg()
                            .path("ph:check")
                            .flex_none()
                            .size(px(tokens::ICON_SIZE_XS))
                            .text_color(theme.bar.on_ink),
                    )
            });
            let header = div()
                .flex()
                .items_center()
                .gap(px(tokens::SIDEBAR_ROW_GAP))
                .text_size(ui::font_px(cx, tokens::SIDEBAR_CAPTION_FONT_SIZE))
                .children(selected_mark)
                .child(
                    div()
                        .flex_none()
                        .font_weight(if selected {
                            FontWeight::BOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if selected {
                            theme.bar.on_ink
                        } else {
                            theme.text
                        })
                        .child(highlighted_text(page, &query_for_rows, highlight)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .when(selected, |d| {
                            d.font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.bar.on_ink)
                        })
                        .when(!selected, |d| d.text_color(theme.muted))
                        .child(highlighted_text(kind, &query_for_rows, highlight)),
                )
                .children(chip)
                .children(delete);
            let mut body = div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(px(tokens::SIDEBAR_ROW_GAP))
                .child(header);
            if let Some(style) = &row.shape_style {
                let stroke_rgb = style.stroke_color.or(style.fill_color);
                let stroke_h = style
                    .stroke_width_tenths
                    .map_or(2.0, |t| (t as f32 / 10.0).clamp(2.0, 8.0));
                let opacity = f32::from(style.opacity_hundredths) / 100.0;
                let style_label = style.label(&strings);
                heading.push_str(" · ");
                heading.push_str(&style_label);
                let stroke_bar = div()
                    .flex_none()
                    .w(px(32.))
                    .h(px(stroke_h))
                    .rounded_full()
                    .opacity(opacity)
                    .bg(stroke_rgb.map_or(theme.text, |[r, g, b]| {
                        gpui::rgb(u32::from_be_bytes([0, r, g, b])).into()
                    }));
                let fill_swatch = style.fill_color.map(|[r, g, b]| {
                    div()
                        .flex_none()
                        .size(px(tokens::ICON_SIZE_XS))
                        .rounded(px(tokens::RADIUS_SM))
                        .border_1()
                        .border_color(theme.border)
                        .opacity(opacity)
                        .bg(gpui::rgb(u32::from_be_bytes([0, r, g, b])))
                });
                body = body.child(
                    div()
                        .id((gpui::ElementId::from("note-shape-style"), id.clone()))
                        .flex()
                        .items_center()
                        .gap(px(tokens::SIDEBAR_ROW_GAP))
                        .min_h(ui::font_px(cx, 2.3 * 1.35 * tokens::SIDEBAR_ROW_FONT_SIZE))
                        .child(stroke_bar)
                        .children(fill_swatch)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(ui::font_px(cx, tokens::SIDEBAR_ROW_FONT_SIZE))
                                .text_color(theme.text)
                                .truncate()
                                .child(highlighted_text(style_label, &query_for_rows, highlight)),
                        ),
                );
            }
            // The user's own note comes first, then the words it is about, drawn as they are marked.
            for (text, lines, marked) in
                [(&row.text, 3, row.words.is_empty()), (&row.words, 2, true)]
            {
                if text.is_empty() {
                    continue;
                }
                let mut preview = div()
                    .text_size(ui::font_px(cx, tokens::FONT_SIZE_SM))
                    .line_clamp(lines)
                    .when(crate::ocr::review::paragraph_rtl(text, false), |d| {
                        d.text_right()
                    });
                if marked {
                    row.decorate_preview(preview.text_style(), theme.text);
                }
                body = body.child(preview.child(highlighted_wrapped_text(
                    text.clone(),
                    &query_for_rows,
                    highlight,
                    Some(lines),
                )));
            }
            let time_label = time_label(row.display_ms, &strings).unwrap_or_default();
            if !row.author.is_empty() || !time_label.is_empty() {
                let mut meta = div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                    .text_color(theme.muted)
                    .min_w_0();
                if !row.author.is_empty() {
                    meta = meta.child(div().truncate().child(highlighted_text(
                        row.author.clone(),
                        &query_for_rows,
                        highlight,
                    )));
                }
                if !row.author.is_empty() && !time_label.is_empty() {
                    meta = meta.child("·");
                }
                if !time_label.is_empty() {
                    meta = meta.child(div().flex_none().child(time_label.clone()));
                }
                body = body.child(meta);
            }
            for (author, text) in &row.replies {
                let matching = !query_for_rows.is_empty()
                    && (author.to_lowercase().contains(&query_for_rows)
                        || text.to_lowercase().contains(&query_for_rows));
                body = body.child(
                    div()
                        .ml_2()
                        .pl_2()
                        .border_l_2()
                        .border_color(theme.border)
                        .flex()
                        .flex_col()
                        .text_size(ui::font_px(cx, tokens::FONT_SIZE_SM))
                        .child(
                            div()
                                .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                                .text_color(theme.muted)
                                .when(!matching, |d| d.truncate())
                                .child(highlighted_text(
                                    author.clone(),
                                    &query_for_rows,
                                    highlight,
                                )),
                        )
                        // An answer opens nowhere else, so all of it is here.
                        .child(highlighted_wrapped_text(
                            text.clone(),
                            &query_for_rows,
                            highlight,
                            None,
                        )),
                );
            }
            div()
                .pb_1()
                .child(
                    div()
                        .id((gpui::ElementId::from("note-row"), id.clone()))
                        .group(row_group)
                        .track_focus(&row_focus)
                        .role(Role::ListBoxOption)
                        .aria_label(row.accessible_name(&heading, &time_label))
                        .aria_selected(selected)
                        .keyboard_control(theme)
                        .when(row.deletable, |card| {
                            card.on_key_down(move |event: &gpui::KeyDownEvent, window, cx| {
                                if matches!(event.keystroke.key.as_str(), "delete" | "backspace")
                                    && !event.keystroke.modifiers.modified()
                                {
                                    cx.stop_propagation();
                                    key_delete_entity.update(cx, |viewer, cx| {
                                        viewer.delete_note(&key_delete_id, window, cx);
                                    });
                                }
                            })
                        })
                        .relative()
                        .px_2()
                        .py(px(tokens::SIDEBAR_ROW_PADDING_BLOCK))
                        .border_b_1()
                        .border_color(theme.border)
                        .when(selected, |card| {
                            card.rounded(px(tokens::CONTROL_RADIUS))
                                .border_color(gpui::transparent_black())
                        })
                        .control_states(theme.bar, selected)
                        .map(crate::ui::navigation_cursor)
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
                        .on_click(move |event: &ClickEvent, window, cx| {
                            let focus_id = focus_id.clone();
                            focus_entity.update(cx, |viewer, cx| {
                                viewer.activate_note_row(
                                    focus_id,
                                    event.click_count() == 2,
                                    window,
                                    cx,
                                );
                            });
                        }),
                )
                .into_any_element()
        })
        .flex_1()
        .size_full();
        panel
            .child(div().id("notes-list").flex_1().min_h_0().child(listed))
            .into_any_element()
    }

    /// The sidebar's 4-icon tab strip (`AppSidebarShell.vue` parity):
    /// Pages, Annotations, Bookmarks, and Search (C6, Handoff 12).
    pub(super) fn sidebar_tabs(
        &self,
        // `None`: a page without a document is in use, and no tab can open.
        panel: Option<Panel>,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let strings = active.strings.clone();
        let tab = |id: &'static str, which: Panel, key: &'static str, icon: &'static str| {
            let on = panel == Some(which);
            let label = strings.text(key).to_owned();
            div()
                .id(id)
                .role(Role::Tab)
                .aria_label(label.clone())
                .aria_selected(on)
                .relative()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .justify_center()
                .gap_1()
                .h(ui::font_px(cx, tokens::CONTROL_HEIGHT_MD))
                .px_1p5()
                .rounded_md()
                .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted)
                .when(on, |d| d.font_weight(FontWeight::SEMIBOLD))
                .child(gpui::svg().path(icon).size(px(15.)).text_color(if on {
                    theme.primary
                } else {
                    theme.muted
                }))
                .when(compact, |d| d.app_tooltip(label.clone(), ""))
                .when(!compact, |d| d.child(div().truncate().child(label)))
                .map(|tab| {
                    if panel.is_none() {
                        return tab
                            .opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                            .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
                    }
                    tab.keyboard_control(theme)
                        .control_states(theme.bar.lifting(theme.text), on)
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                            viewer.show_sidebar_panel(which, window, cx)
                        }))
                })
        };
        let entity = cx.entity();
        div()
            .on_children_prepainted(move |bounds: Vec<Bounds<Pixels>>, _, cx| {
                entity.update(cx, |viewer, _| {
                    for (id, bounds) in [
                        "sidebar-annotations",
                        "sidebar-pages",
                        "sidebar-bookmarks",
                        "sidebar-search",
                        "sidebar-attachments",
                    ]
                    .into_iter()
                    .zip(bounds)
                    {
                        viewer.sidebar_bounds.insert(id, bounds);
                    }
                })
            })
            .id("sidebar-tabs")
            .debug_selector(|| "sidebar-tabs".into())
            .role(Role::TabList)
            .aria_label(
                cx.global::<Settings>()
                    .active
                    .strings
                    .text("sidebar.panelLabel")
                    .to_owned(),
            )
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_1p5()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .child(tab(
                "sidebar-annotations",
                Panel::Annotations,
                "sidebar.annotations",
                "ph:chat",
            ))
            .child(tab(
                "sidebar-pages",
                Panel::Pages,
                "sidebar.pages",
                "ph:file",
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
            .children(self.has_attachments().then(|| {
                tab(
                    "sidebar-attachments",
                    Panel::Attachments,
                    "sidebar.attachments",
                    "ph:paperclip",
                )
            }))
            .into_any_element()
    }

    /// The sidebar panel header (`AppSidebarShell.vue`): localized active tab
    /// title in Stable's display serif font on the left and live count summary
    /// on the right.
    pub(super) fn sidebar_header(
        &self,
        panel: Panel,
        summary: Option<String>,
        theme: Theme,
        strings: &Strings,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title_key = match panel {
            Panel::Pages => "sidebar.pages",
            Panel::Annotations => "sidebar.annotations",
            Panel::Bookmarks => "sidebar.bookmarks",
            Panel::Search => "sidebar.search",
            Panel::Attachments => "sidebar.attachments",
        };
        let scale = cx.global::<Settings>().active.scale();
        let annotations_more = (panel == Panel::Annotations).then(|| {
            let more_bounds = Rc::new(Cell::new(Bounds::default()));
            let measured = more_bounds.clone();
            let trigger_bounds = more_bounds.clone();
            let more_open = self.menu_opened_by("annotations-more", cx);
            let more_focus = self
                .tab
                .sidebar
                .as_ref()
                .map(|s| s.annotations_more.clone());
            let viewer_open = cx.entity().downgrade();
            ui::menu::switch_on_press(
                div()
                    .relative()
                    .flex_none()
                    .child(
                        ui::IconButton::new(
                            "annotations-more",
                            "ph:dots-three",
                            strings.text("annotations.moreOptions").to_owned(),
                        )
                        .size(px(tokens::CONTROL_HEIGHT_SM * scale))
                        .open(more_open)
                        .when_some(more_focus, |btn, handle| btn.focus_handle(handle))
                        .on_click(cx.listener(
                            move |viewer, _, window, cx| {
                                viewer.open_annotations_more_menu(more_bounds.get(), window, cx);
                            },
                        )),
                    )
                    .child(
                        canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .inset_0(),
                    ),
                move |cx| {
                    viewer_open.upgrade().is_some_and(|viewer| {
                        viewer.read(cx).menu_opened_by("annotations-more", cx)
                    })
                },
                cx.listener(move |viewer, _: &MouseDownEvent, window, cx| {
                    viewer.open_annotations_more_menu(trigger_bounds.get(), window, cx);
                }),
            )
        });
        div()
            .id("sidebar-header")
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap_2()
            .px(px(if panel == Panel::Annotations {
                tokens::SPACE_12XL
            } else {
                tokens::SIDEBAR_ROW_PADDING_INLINE
            } * scale))
            .pt(px(tokens::SPACE_9XL * scale))
            .pb(px(tokens::SPACE_SM * scale))
            .child(
                div()
                    .debug_selector(|| "sidebar-header-title".into())
                    .font_family(crate::ui::display_font(cx))
                    .text_size(px(tokens::TEXT_SIZE_TITLE_LG * scale))
                    .font_weight(FontWeight::MEDIUM)
                    .line_height(gpui::relative(1.25))
                    .text_color(theme.strong)
                    .truncate()
                    .child(strings.text(title_key).to_owned()),
            )
            // Two halves share the sidebar: it says which document this is.
            .when(self.tab.context.is_split, |d| {
                d.child(
                    div()
                        .id("sidebar-header-document")
                        .debug_selector(|| "sidebar-header-document".into())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                        .text_color(theme.muted)
                        .child(self.shown_title(cx)),
                )
            })
            .when_some(annotations_more, |d, button| d.child(button))
            .when_some(summary.filter(|s| !s.is_empty()), |d, summary| {
                d.child(
                    div()
                        .id("sidebar-header-summary")
                        .flex_none()
                        .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                        .text_color(theme.muted)
                        .child(summary),
                )
            })
            .into_any_element()
    }

    pub(super) fn show_sidebar_panel(
        &mut self,
        panel: Panel,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_inline_editors(window, cx);
        self.note_bounds.clear();
        self.rested = false;
        let reading = self.focus.clone();
        let sidebar = self.sidebar_mut(cx);
        sidebar.panel = panel;
        let focus = match panel {
            Panel::Pages => {
                window.focus(&sidebar.focuses.rail, cx);
                None
            }
            Panel::Annotations | Panel::Attachments => {
                window.focus(&reading, cx);
                None
            }
            Panel::Bookmarks => {
                window.focus(&sidebar.focuses.outline, cx);
                None
            }
            Panel::Search => {
                let text = sidebar.text.clone();
                let label = cx
                    .global::<Settings>()
                    .active
                    .strings
                    .text("sidebar.search")
                    .to_owned();
                Some(
                    sidebar
                        .query
                        .get_or_insert_with(|| Self::new_query_field(&text, label, cx))
                        .clone(),
                )
            }
        };
        if let Some(field) = focus {
            window.focus(&field.focus_handle(cx), cx);
        }
        self.record(json!({"event":"sidebar-panel","panel":format!("{panel:?}")}));
        self.search_visibility_changed(cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::annotations::Identity;

    fn entity(id: &str, page_index: u32, kind: Kind, fields: Value) -> Entity {
        Entity {
            kind,
            identity: Identity {
                id: id.into(),
                pdf_ref: Some("8 0 R".into()),
            },
            page_index,
            revision: 0,
            persisted_revision: 0,
            deleted: false,
            author: Some("Reviewer".into()),
            materialized: false,
            image_data: None,
            fields: fields.as_object().unwrap().clone(),
        }
    }

    #[test]
    fn annotation_card_labels_inline_text_and_decorates_markup() {
        let textbox = row(
            &entity("text", 0, Kind::TextBox, json!({"text": "Example"})),
            &Strings::default(),
        );
        assert_eq!(Strings::default().text(textbox.kind), "Text Box");
        let color: gpui::Hsla = gpui::rgb(0xab1234).into();
        for (subtype, highlight, underline, strikeout) in [
            ("Highlight", Some(color.opacity(0.45)), None, None),
            ("Underline", None, Some(false), None),
            ("Squiggly", None, Some(true), None),
            ("StrikeOut", None, None, Some(color)),
        ] {
            let markup = row(
                &entity(
                    "mark",
                    0,
                    Kind::TextMarkup,
                    json!({
                        "subtype": subtype, "contents": "Example", "color": "#ab1234"
                    }),
                ),
                &Strings::default(),
            );
            let mut style = TextStyleRefinement::default();
            markup.decorate_preview(&mut style, gpui::rgb(0).into());
            assert_eq!(
                (
                    style.background_color,
                    style.underline.map(|line| (line.wavy, line.color)),
                    style.strikethrough.and_then(|line| line.color),
                ),
                (
                    highlight,
                    underline.map(|wavy| (wavy, Some(color))),
                    strikeout
                ),
                "{subtype}"
            );
        }
    }

    #[test]
    fn annotation_time_keeps_the_instant_and_uses_the_selected_language() {
        let instant = parse_timestamp_ms(&json!("2026-06-15T12:34:00Z")).unwrap();
        assert_eq!(
            parse_timestamp_ms(&json!("2026-06-15T16:34:00+04:00")),
            Some(instant)
        );
        assert_eq!(
            parse_timestamp_ms(&json!("D:20260615080400-04'30'")),
            Some(instant)
        );
        // Without a zone the written time is what is shown.
        for written in ["D:20260615140000", "2026-06-15T14:00:00"] {
            let read = parse_timestamp_ms(&json!(written)).unwrap();
            assert_eq!(
                crate::local_time::local_datetime(read).unwrap().to_string(),
                "2026-06-15T14:00:00"
            );
        }
        assert!(
            time_label(Some(instant), &Strings::default())
                .unwrap()
                .starts_with("Jun ")
        );
    }

    #[test]
    fn annotation_time_sorts_only_by_creation_and_displays_modification() {
        let note = entity(
            "only-modified",
            0,
            Kind::Note,
            json!({
                "createdAt": null, "modifiedAt": 1781526840000_i64
            }),
        );
        assert_eq!(created_timestamp_ms(&note), None);
        assert_eq!(display_timestamp_ms(&note), Some(1781526840000));
    }

    #[test]
    fn annotation_time_falls_back_to_creation_for_the_legacy_epoch() {
        for modified in [json!(0), json!("D:19700101000000Z")] {
            let mut note = entity("legacy", 0, Kind::Note, json!({"modifiedAt": modified}));
            assert_eq!(display_timestamp_ms(&note), None);
            note.fields
                .insert("createdAt".into(), json!(1781526840000_i64));
            assert_eq!(display_timestamp_ms(&note), Some(1781526840000));
        }
    }

    #[gpui::test]
    fn the_page_reads_its_notes_and_marks_after_its_text(cx: &mut gpui::TestAppContext) {
        use crate::{
            pilot_edit::NoteDraft,
            viewport::tab::tests::{PAGE, editable_tab},
        };
        let (dir, view, cx) = editable_tab("a11y-page-notes", cx);
        cx.simulate_accessibility_activation();
        let (words, note) = cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                doc.text = crate::selection::tests::linked_page(json!([]));
                assert!(doc.text.select_all());
                let selected = doc.text.selected();
                let words = selected[0].1.text.split_whitespace().collect::<Vec<_>>();
                let words = words.join(" ");
                let mut edits = doc.edits.clone().unwrap();
                edits
                    .markup("Highlight", 0, PAGE, &selected[0].1.quads, "#ffdf40", 0.5)
                    .unwrap();
                doc.text.clear();
                let mut note = NoteDraft::sticky(0, PAGE, [62., 700.], "#00ffff").unwrap();
                note.text = "Check this".into();
                let id = note.id().to_owned();
                edits.accept_sticky(note).unwrap();
                viewer.commit_edits(edits, cx);
                window.focus(&viewer.focus, cx);
                (words, id)
            })
        });
        assert!(!words.is_empty());
        let page = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let nodes = crate::ui::a11y_nodes(window);
                let page = nodes
                    .values()
                    .find(|node| node["aria"]["role"] == "Document")
                    .unwrap();
                page["children"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|id| nodes[id.as_str().unwrap()]["aria"].clone())
                    .collect::<Vec<_>>()
            })
        };
        let read = page(cx);
        let at = |role: &str| {
            read.iter()
                .position(|aria| aria["role"] == role)
                .unwrap_or_else(|| panic!("no {role} in {read:#?}"))
        };
        assert!(at("TextRun") < at("Mark"), "{read:#?}");
        assert_eq!(read[at("Mark")]["label"], format!("Highlight · {words}"));
        let button = &read[at("Button")];
        assert_eq!(button["label"], "Note · Check this");
        let actions = button["on_action"].as_array().unwrap();
        for action in ["Click", "Focus"] {
            assert!(actions.iter().any(|on| on == action), "{actions:?}");
        }

        // Tab puts the reader on the note, and Enter opens it.
        cx.simulate_keystrokes("tab");
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert_eq!(
                    viewer.editor.note_tooltip.keyboard_focused_id(),
                    Some(note.as_str())
                );
                viewer.activate_note_row(note.clone(), true, window, cx);
                assert_eq!(viewer.note_draft(cx).unwrap().text, "Check this");
            })
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn delete_on_a_link_spares_the_note_that_had_the_keyboard_before(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            pilot_edit::NoteDraft,
            viewport::tab::tests::{PAGE, editable_tab},
        };
        let (dir, view, cx) = editable_tab("a11y-note-then-link", cx);
        let note = cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                doc.text = crate::selection::tests::linked_page(json!([
                    {"subtype":"Link","id":"a","rect":[100,680,150,720],"dest":[1]}
                ]));
                let mut edits = doc.edits.clone().unwrap();
                let mut note = NoteDraft::sticky(0, PAGE, [62., 700.], "#00ffff").unwrap();
                note.text = "Keep this".into();
                let id = note.id().to_owned();
                edits.accept_sticky(note).unwrap();
                viewer.commit_edits(edits, cx);
                window.focus(&viewer.focus, cx);
                id
            })
        });
        cx.run_until_parked();
        let focus_note = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.focus_note_marker(&note, window, cx);
                    assert_eq!(viewer.editor.selected(), Some(note.as_str()));
                });
            });
            cx.run_until_parked();
        };
        let assert_kept = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.read(|cx| {
                let viewer = view.read(cx);
                let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
                assert!(
                    edits.live().any(|entity| entity.identity.id == note),
                    "Delete on the link deleted the note"
                );
                assert_eq!(viewer.editor.selected(), None);
                assert_eq!(viewer.editor.note_tooltip.keyboard_focused_id(), None);
            });
        };

        // Tab goes from the note to the link.
        focus_note(cx);
        cx.simulate_keystrokes("tab");
        let link = view.update(cx, |viewer, _| {
            let text = &mut viewer.document.as_mut().unwrap().text;
            let link = text.leave_link().expect("Tab reaches the link");
            text.focus_link(link);
            link
        });
        cx.simulate_keystrokes("delete");
        assert_kept(cx);

        // A screen reader puts the focus on the link itself.
        focus_note(cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.focus_link(link, window, cx));
        });
        cx.simulate_keystrokes("delete");
        assert_kept(cx);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_press_on_a_note_the_other_view_deleted_opens_nothing(cx: &mut gpui::TestAppContext) {
        use crate::{
            pilot_edit::NoteDraft,
            viewport::tab::tests::{PAGE, linked},
        };
        let (views, cx) = linked(cx, "stale-note-press");
        let (view, other) = cx.read(|cx| (views.read(cx).a.clone(), views.read(cx).b.clone()));
        let add = |x, text: &str, cx: &mut gpui::VisualTestContext| {
            let id = view.update(cx, |viewer, cx| {
                let mut edits = viewer.document.as_ref().unwrap().edits.clone().unwrap();
                let mut note = NoteDraft::sticky(0, PAGE, [x, 700.], "#00ffff").unwrap();
                note.text = text.into();
                let id = note.id().to_owned();
                edits.accept_sticky(note).unwrap();
                viewer.commit_edits(edits, cx);
                id
            });
            cx.run_until_parked();
            id
        };
        let delete_in_other_view = |id: &str, cx: &mut gpui::VisualTestContext| {
            other.update(cx, |viewer, cx| {
                viewer.editor.select(Some(id.to_owned()));
                viewer.delete_annotation(cx);
            });
            cx.run_until_parked();
            cx.read(|cx| {
                let doc = view.read(cx).document.as_ref().unwrap();
                assert!(doc.edits.as_ref().unwrap().get(id).is_none());
            });
        };
        let press = |id: &str, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.activate_note_row(id.to_owned(), true, window, cx);
                });
            });
            cx.run_until_parked();
            cx.read(|cx| {
                view.read(cx)
                    .note_draft(cx)
                    .map(|note| note.id().to_owned())
            })
        };
        let kept = add(62., "Kept", cx);
        let first = add(162., "First", cx);
        let second = add(262., "Second", cx);

        // The kept note is selected, then its editor is open: a press on a deleted one opens neither.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert!(viewer.focus_note(&kept, window, cx))
            });
        });
        delete_in_other_view(&first, cx);
        assert_eq!(press(&first, cx), None);

        assert_eq!(press(&kept, cx), Some(kept.clone()));
        delete_in_other_view(&second, cx);
        assert_eq!(press(&second, cx), Some(kept));
        cx.read(|cx| assert_eq!(view.read(cx).open_note_texts(cx), ["Kept"]));
        let dir = cx.read(|cx| views.read(cx).dir.clone());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_comment_click_reveals_the_turned_marker_on_both_axes(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("turned-comment", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let note = entity(
                    "corner",
                    0,
                    Kind::Note,
                    json!({
                        "contents": "Corner",
                        "position": {"left":0.91,"top":0.05,"width":0.04,"height":0.04}
                    }),
                );
                edits.import(vec![note], "rev-1").unwrap();
                viewer.commit_edits(edits, cx);
                viewer.rotation = 90;
                viewer.zoom = crate::viewport::Zoom::Manual(4.);
                viewer.jump(1);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();
        let point = cx.read(|cx| view.read(cx).note_bounds["corner"].0.center());
        cx.simulate_click(point, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            let g = viewer.geometry.as_ref().unwrap();
            let sheet = g.page_rects[0];
            let x = sheet.left + 0.93 * sheet.width - viewer.scroll.left;
            let y = sheet.top + 0.93 * sheet.height - g.physical_scroll_origin - viewer.scroll.top;
            assert!((0.0..viewer.viewport.0).contains(&x), "x={x}");
            assert!((0.0..viewer.viewport.1).contains(&y), "y={y}");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_time_in_the_note_popup_matches_the_list(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("popup-time", cx);
        cx.simulate_accessibility_activation();
        let note = entity(
            "dated",
            0,
            Kind::Note,
            json!({
                "contents": "Summer", "createdAt": 1781440440000_i64, "modifiedAt": 1781526840000_i64,
                "position": {"left":0.2,"top":0.2,"width":0.05,"height":0.05}
            }),
        );
        let expected = time_label(
            row(&note, &Strings::default()).display_ms,
            &Strings::default(),
        )
        .unwrap();
        let draft = crate::pilot_edit::NoteDraft::editing(&note).unwrap();
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.edit_draft(draft, window, cx)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(tree.contains("note-window"));
            assert!(
                !expected.is_empty() && tree.contains(&expected),
                "missing {expected}"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn selection_reuses_prepared_rows_and_filtering_replaces_them(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("prepared-rows", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let note = entity("a", 0, Kind::Note, json!({"contents":"Alpha"}));
                edits.import(vec![note], "rev-1").unwrap();
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let (first, _, _) = viewer.note_rows("", cx).unwrap();
                assert_eq!(first.len(), 1);
                viewer.focus_note("a", window, cx);
                let (selected, _, _) = viewer.note_rows("", cx).unwrap();
                assert!(Rc::ptr_eq(&first, &selected), "selection rebuilt every row");
                assert!(viewer.note_rows("absent", cx).unwrap().0.is_empty());
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits
                    .update(
                        "a",
                        json!({"contents":"Previously absent"})
                            .as_object()
                            .unwrap()
                            .clone(),
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                assert_eq!(viewer.note_rows("absent", cx).unwrap().0.len(), 1);
            })
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_highlight_shows_the_words_it_marks_and_the_filter_finds_them(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("marked-words", cx);
        cx.simulate_accessibility_activation();
        let mark = |id: &str, contents: &str, left: f64| {
            let quad = json!({"left": left, "top": 0.08, "width": 0.1, "height": 0.05});
            let mut mark = entity(
                id,
                0,
                Kind::TextMarkup,
                json!({"subtype": "Highlight", "contents": contents, "color": "#ffd400",
                    "opacity": 0.5, "quadPoints": [quad]}),
            );
            mark.identity.pdf_ref = Some(format!("{} 0 R", id.len()));
            mark
        };
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                // The page reads "A😀".
                let marks = vec![mark("noted", "Check", 0.15), mark("bare", "", 0.18)];
                edits.import(marks, "rev-1").unwrap();
                viewer.commit_edits(edits, cx);
                viewer.document.as_mut().unwrap().text =
                    crate::selection::tests::linked_page(json!([]));
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.read_marked_words(cx);
            })
        });
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            let words = |viewer: &mut Viewer, query: &str, cx: &gpui::App| {
                let (rows, _, _) = viewer.note_rows(query, cx).unwrap();
                let words = |row: &Row| (row.id.clone(), row.text.clone(), row.words.clone());
                let mut words: Vec<_> = rows.iter().map(words).collect();
                words.sort();
                words
            };
            let bare = ("bare".to_owned(), String::new(), "😀".to_owned());
            let noted = ("noted".to_owned(), "Check".to_owned(), "A😀".to_owned());
            assert_eq!(words(viewer, "", cx), [bare, noted.clone()]);
            assert_eq!(words(viewer, "a😀", cx), [noted]);
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(tree.contains("Page 1 · Highlight · Check · A😀"), "{tree}");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn open_highlight_comment_keeps_its_quoted_words_and_filter_match(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("open-highlight-quote", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let quad = json!({"left": 0.15, "top": 0.08, "width": 0.1, "height": 0.05});
                let mut mark = entity(
                    "noted",
                    0,
                    Kind::TextMarkup,
                    json!({"subtype": "Highlight", "contents": "Check", "color": "#ffd400",
                        "opacity": 0.5, "quadPoints": [quad]}),
                );
                mark.identity.pdf_ref = Some("5 0 R".into());
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.import(vec![mark], "rev-1").unwrap();
                viewer.commit_edits(edits, cx);
                viewer.document.as_mut().unwrap().text =
                    crate::selection::tests::linked_page(json!([]));
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.read_marked_words(cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.activate_note_row("noted".into(), true, window, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_input(" unrelated");
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            let rows = |viewer: &mut Viewer, query: &str, cx: &gpui::App| {
                viewer
                    .note_rows(query, cx)
                    .unwrap()
                    .0
                    .iter()
                    .map(|r| (r.id.clone(), r.text.clone(), r.words.clone()))
                    .collect::<Vec<_>>()
            };
            let expected = vec![(
                "noted".to_owned(),
                "Check unrelated".to_owned(),
                "A😀".to_owned(),
            )];
            assert_eq!(rows(viewer, "", cx), expected);
            assert_eq!(rows(viewer, "a😀", cx), expected);
            assert_eq!(rows(viewer, "unrelated", cx), expected);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_list_delays_loading_and_offers_retry_after_cancel(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("cancel-import", cx);
        cx.simulate_accessibility_activation();
        let shared = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.shared().unwrap().clone()
            })
        });
        cx.update(|window, cx| {
            shared.update(cx, |doc, cx| {
                doc.edits = Some(crate::pilot_edit::PilotEdit::new(
                    dir.join("sample.pdf"),
                    None,
                ));
                doc.set_total_pages(2280);
                doc.import(cx);
            });
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(!tree.contains("notes-loading") && !tree.contains("notes-empty"));
            view.update(cx, |viewer, cx| {
                viewer
                    .notes_import
                    .force_waiting_elapsed_for_test(crate::viewport::LOADING_REVEAL_DELAY);
                cx.notify();
            });
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(tree.contains("notes-loading") && tree.contains("notes-cancel"));
            shared.update(cx, |doc, cx| {
                doc.cancel_import(cx);
                assert_eq!(
                    doc.inventory().unwrap().omissions,
                    [InventoryOmission::Cancelled]
                );
                let save = doc.begin_save(
                    crate::workspace::document::SaveIntent::Save,
                    "rev-1",
                    std::sync::Arc::from([]),
                    cx,
                );
                assert!(matches!(save, Some(Err(error)) if error.code == "unchanged"));
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(tree.contains("notes-retry") && !tree.contains("notes-empty"));
            shared.update(cx, |doc, cx| {
                doc.import(cx);
                assert!(doc.importing_annotations() && doc.inventory().is_none());
                doc.cancel_import(cx);
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(
                shared.read(cx).inventory().unwrap().omissions,
                [InventoryOmission::Cancelled]
            )
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_list_shows_a_whole_reply_with_and_without_a_filter(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("full-reply", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let reply = format!("{} Needle", "a long sentence in the reply ".repeat(15));
                let note = entity(
                    "parent",
                    0,
                    Kind::Note,
                    json!({
                        "contents": "Parent",
                        "replies": [{"author": "Reviewer", "contents": reply}]
                    }),
                );
                edits.import(vec![note], "rev-1").unwrap();
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                let field = viewer
                    .tab
                    .sidebar
                    .as_mut()
                    .unwrap()
                    .notes_filter(cx)
                    .read(cx)
                    .field()
                    .clone();
                window.focus(&field.focus_handle(cx), cx);
            })
        });
        cx.run_until_parked();
        let before = cx.update(|_, cx| view.read(cx).note_bounds["parent"].0.size.height);
        cx.simulate_input("needle");
        cx.run_until_parked();
        let after = cx.update(|_, cx| view.read(cx).note_bounds["parent"].0.size.height);
        assert!(before > gpui::px(150.), "the reply is cut at {before:?}");
        assert!(after >= before, "the filter cuts it at {after:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_list_exposes_omissions_to_both_agent_resources(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("agent-omissions", cx);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.shared().unwrap().update(cx, |doc, _| {
                    doc.set_test_inventory(crate::pilot_edit::AnnotationInventory {
                        complete: false,
                        omissions: vec![InventoryOmission::RecordCap],
                        total_page_count: 2280,
                        scanned_page_count: 2280,
                        total_records: 10001,
                        unreadable_pages: Vec::new(),
                    });
                });
                for action in ["annotation.list", "annotation.list_notes"] {
                    let crate::viewport::agent::Run::Done(reply) = v
                        .agent_action(action, &serde_json::Map::new(), false, window, cx)
                        .unwrap()
                    else {
                        panic!("expected list")
                    };
                    assert_eq!(reply["inventoryComplete"], false);
                    assert_eq!(reply["inventoryOmissions"], json!(["record-cap"]));
                    assert_eq!(reply["inventoryScannedPageCount"], 2280);
                }
            })
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_list_incomplete_is_never_an_empty_result(cx: &mut gpui::TestAppContext) {
        use crate::pilot_edit::AnnotationInventory;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("incomplete-list", cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.shared().unwrap().update(cx, |doc, cx| {
                    doc.set_test_inventory(AnnotationInventory {
                        complete: false,
                        omissions: vec![InventoryOmission::RecordCap],
                        total_page_count: 2280,
                        scanned_page_count: 2280,
                        total_records: 10001,
                        unreadable_pages: Vec::new(),
                    });
                    cx.notify();
                });
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(tree.contains("notes-inventory-incomplete"));
            assert!(!tree.contains("notes-empty"));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_list_shows_the_selected_filled_rectangle_and_its_zero_width_stroke(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("filled-row", cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let rect = entity(
                    "box",
                    0,
                    Kind::Shape,
                    json!({
                        "tool": "rectangle", "strokeColor": "#cc0000", "strokeWidth": 0,
                        "fill": "#00cc11", "opacity": 1,
                        "rect": {"left": 0.2, "top": 0.2, "width": 0.2, "height": 0.1},
                    }),
                );
                let note = entity("note", 0, Kind::Note, json!({"contents": "other"}));
                edits.import(vec![rect, note], "rev-1").unwrap();
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.editor.select(Some("box".into()));
            });
        });
        cx.run_until_parked();
        let (box_row, note_row) = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(
                tree.contains("Page 1 · Rectangle · Stroke 0 pt"),
                "missing shape summary"
            );
            let box_row = view.read(cx).note_bounds["box"].0;
            let note_row = view.read(cx).note_bounds["note"].0;
            let center = box_row.scale(window.scale_factor()).center();
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            let paints = window.painted_quads();
            let bounds = paints
                .iter()
                .find(|quad| {
                    quad.background == gpui::solid_background(theme.bar.on)
                        && quad.bounds.contains(&center)
                })
                .expect("missing selected fill")
                .bounds;
            let in_row = |color: gpui::Hsla| {
                paints.iter().find(|quad| {
                    quad.background == gpui::solid_background(color)
                        && bounds.contains(&quad.bounds.center())
                })
            };
            assert!(
                in_row(theme.primary).is_none(),
                "selected row uses soft on fill, not a leading stripe"
            );
            let chip = in_row(gpui::rgb(0xcc0000).into()).expect("missing colour chip");
            assert!(chip.bounds.center().x > bounds.center().x);
            let fill = in_row(gpui::rgb(0x00cc11).into()).expect("missing fill swatch");
            assert!(fill.bounds.center().y > chip.bounds.center().y);
            (box_row, note_row)
        });
        let mark = cx
            .debug_bounds("note-selected-mark")
            .expect("selected annotation card renders a check mark");
        assert!(mark.size.width > px(0.) && mark.size.height > px(0.));
        assert!(
            box_row.contains(&mark.center()),
            "selection mark must lie inside the selected card"
        );
        assert!(
            !note_row.contains(&mark.center()),
            "unselected card must not carry the selection mark"
        );
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some("note".into()));
            cx.notify();
        });
        cx.run_until_parked();
        let (box_row, note_row) = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let bounds = &view.read(cx).note_bounds;
            (bounds["box"].0, bounds["note"].0)
        });
        let moved_mark = cx
            .debug_bounds("note-selected-mark")
            .expect("newly selected annotation card renders the check mark");
        assert!(
            note_row.contains(&moved_mark.center()) && !box_row.contains(&moved_mark.center()),
            "selection mark must move with selection"
        );
        view.update(cx, |viewer, cx| {
            viewer.editor.select(None);
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("note-selected-mark").is_none(),
            "unselected cards render no selection mark"
        );
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let field = viewer
                    .tab
                    .sidebar
                    .as_mut()
                    .unwrap()
                    .notes_filter(cx)
                    .read(cx)
                    .field()
                    .clone();
                window.focus(&field.focus_handle(cx), cx);
            });
        });
        cx.simulate_input("0 pt");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(tree.contains("1 of 2") && tree.contains("Page 1 · Rectangle · Stroke 0 pt"));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_list_names_its_search_and_counts_filtered_matches(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("filter-count", cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let (_, mut edits) = v.edit_snapshot().unwrap();
                let mut alpha = entity("alpha", 0, Kind::Note, json!({"contents":"Alpha"}));
                let beta = entity("beta", 1, Kind::Note, json!({"contents":"Beta"}));
                alpha.identity.pdf_ref = Some("9 0 R".into());
                edits.import(vec![alpha, beta], "rev-1").unwrap();
                v.commit_edits(edits, cx);
                v.toggle_sidebar(window, cx);
                v.show_sidebar_panel(Panel::Annotations, window, cx);
                let field = v
                    .tab
                    .sidebar
                    .as_mut()
                    .unwrap()
                    .notes_filter(cx)
                    .read(cx)
                    .field()
                    .clone();
                window.focus(&field.focus_handle(cx), cx);
            })
        });
        for (query, count) in [("", "(2)"), ("Al", "1 of 2"), ("x", "0 of 2")] {
            if !query.is_empty() {
                cx.simulate_input(query);
            }
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let tree = window.debug_a11y_tree_json().unwrap();
                assert!(
                    tree.contains(
                        cx.global::<Settings>()
                            .active
                            .strings
                            .text("annotations.searchAnnotations")
                    )
                );
                assert!(tree.contains(count), "missing {count} in {tree}");
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_row_reads_its_kind_text_and_replies_and_the_filter_matches_them() {
        let strings = Strings::default();
        let highlight = entity(
            "a",
            2,
            Kind::TextMarkup,
            json!({"subtype": "Highlight", "contents": "Check this", "color": "#ffd400",
                "createdAt": "2026-04-12T09:30:00Z",
                "replies": [{"author": "Editor", "contents": "Done",
                    "state": "Accepted", "stateModel": "Review"},
                    {"contents": "", "state": "Marked", "stateModel": "Marked"},
                    {"author": "Other", "contents": "", "state": "Deferred", "stateModel": "Own"},
                    {"author": "Nobody", "contents": "  "}]}),
        );
        let found = row(&highlight, &strings);
        assert_eq!(found.kind, "annotations.highlightLabel");
        assert_eq!(found.page, 3);
        assert_eq!(found.color, Some([0xff, 0xd4, 0x00]));
        assert_eq!(found.display_ms, Some(1775986200000));
        let label = time_label(found.display_ms, &strings).unwrap();
        assert_eq!(
            found.replies,
            [
                ("Editor", "Accepted\nDone"),
                ("Unknown author", "Marked"),
                ("Other", "Deferred"),
            ]
            .map(|(author, text)| (author.to_owned(), text.to_owned()))
        );
        assert_eq!(
            found.accessible_name("Page 3 · Highlight", &label),
            format!(
                "Page 3 · Highlight · Check this · Reviewer · {label} · Editor · Accepted\nDone · Unknown author · Marked · Other · Deferred"
            )
        );
        assert!(found.selected(Some("a")) && found.deletable);
        for query in [
            "",
            "check",
            "done",
            "accepted",
            "unknown",
            "editor",
            "reviewer",
            "highlight",
            "p3",
            "page 3",
        ] {
            assert!(matches(&found, query, "highlight", &strings), "{query}");
        }
        assert!(!matches(&found, "p4", "highlight", &strings));
        let restored = Entity {
            identity: Identity {
                id: "a".into(),
                pdf_ref: None,
            },
            ..highlight
        };
        assert!(
            row(&restored, &strings).replies.is_empty(),
            "no object, no replies"
        );
        let mut recovered = restored;
        recovered
            .fields
            .insert("recoveryData".into(), json!("deadbeef"));
        assert_eq!(row(&recovered, &strings).replies, found.replies);
        let ink = entity(
            "b",
            2,
            Kind::Shape,
            json!({"tool": "draw", "strokeColor": "#e11d48", "strokeWidth": 2.5, "fill": "#fde047", "readOnly": true}),
        );
        let found = row(&ink, &strings);
        assert_eq!(found.kind, "annotations.freehandLineLabel");
        assert!(!found.deletable && !found.selected(None));
        let style = found.shape_style.as_ref().expect("shape style preview");
        assert_eq!(style.stroke_width_tenths, Some(25));
        assert_eq!(style.fill_color, Some([0xfd, 0xe0, 0x47]));
        assert!(style.label(&strings).contains("2.5 pt"));
    }

    #[test]
    fn comments_order_by_page_creation_time_then_pdf_reference() {
        let saved = |id, page, reference: &str, fields| {
            let mut annotation = entity(id, page, Kind::Note, fields);
            annotation.identity.pdf_ref = Some(reference.into());
            row(&annotation, &Strings::default())
        };
        let mut rows = [
            saved(
                "p2-early",
                1,
                "7 0 R",
                json!({"createdAt": "2026-01-01T08:00:00Z"}),
            ),
            saved(
                "p1-late",
                0,
                "3 0 R",
                json!({"createdAt": "2026-01-02T12:00:00Z"}),
            ),
            saved("p1-m-only", 0, "4 0 R", json!({"M": "D:20260101120000Z"})),
            saved(
                "p1-early-2",
                0,
                "9 0 R",
                json!({"creationDate": "D:20260101090000Z"}),
            ),
            saved(
                "p1-early-1",
                0,
                "8 0 R",
                json!({"createdAt": "2026-01-01T09:00:00Z"}),
            ),
            saved("p1-undated", 0, "10 0 R", json!({})),
        ];
        rows.sort_by(compare_rows);
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "p1-undated",
                "p1-m-only",
                "p1-early-1",
                "p1-early-2",
                "p1-late",
                "p2-early"
            ],
            "orders by page, then creation time (unknown = 0), then its PDF reference or annotation ID"
        );
    }

    #[test]
    fn ed38_match_byte_ranges_handles_ascii_and_rtl_scripts_safely() {
        let text = "שלום עולם · مرحبا · Hello world";
        let ranges = match_byte_ranges(text, "hello");
        assert_eq!(ranges.len(), 1);
        assert_eq!(&text[ranges[0].clone()], "Hello");
        let rtl_ranges = match_byte_ranges(text, "שלום");
        assert_eq!(rtl_ranges.len(), 1);
        assert_eq!(&text[rtl_ranges[0].clone()], "שלום");
    }

    #[test]
    fn annotation_highlights_follow_the_filter_for_final_sigma_and_expanded_letters() {
        let text = "İXabcX · ΟΔΟΣ · İİ";
        let note = entity("note", 0, Kind::Note, json!({"contents": text}));
        let found = row(&note, &Strings::default());
        for (query, expected) in [
            ("οδος", vec!["ΟΔΟΣ"]),
            ("x", vec!["X", "X"]),
            ("i", vec!["İ", "İ", "İ"]),
        ] {
            assert!(matches(&found, query, "note", &Strings::default()));
            let painted: Vec<_> = match_byte_ranges(text, query)
                .into_iter()
                .map(|range| &text[range])
                .collect();
            assert_eq!(painted, expected);
        }
    }

    #[gpui::test]
    fn annotation_filter_omits_leading_magnifier_and_row_delete_preserves_slot_and_a11y(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("list-polish", cx);
        cx.simulate_resize(gpui::size(px(1960.), px(900.)));
        cx.update(|_, cx| cx.global_mut::<Settings>().active.sidebar_width = 1000.);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits
                    .import(
                        vec![entity("r1", 0, Kind::Note, json!({"contents": "Note one"}))],
                        "rev-1",
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // 1. Filter field has no leading magnifier: clicking 14 px from the left edge
        // lands inside the text input itself rather than on a 14 px + 6 px leading icon.
        let filter_bounds = cx
            .debug_bounds("notes-filter-slot")
            .expect("notes-filter-slot bounds");
        assert!(filter_bounds.size.width <= px(400.));
        let filter_focus = cx.read(|cx| {
            view.read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .notes_query
                .as_ref()
                .unwrap()
                .focus_handle(cx)
        });
        cx.update(|window, cx| window.focus(&filter_focus, cx));
        cx.simulate_input("abcdef");
        cx.run_until_parked();
        cx.simulate_click(
            gpui::point(filter_bounds.left() + px(14.), filter_bounds.center().y),
            gpui::Modifiers::none(),
        );
        cx.simulate_input("X");
        cx.run_until_parked();
        let query_text = cx.read(|cx| {
            view.read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .notes_query
                .as_ref()
                .unwrap()
                .read(cx)
                .text(cx)
                .to_owned()
        });
        assert!(
            !query_text.ends_with('X') && query_text.contains('X'),
            "clicking 14 px from notes-filter left edge should hit the text input (no leading magnifier), got {query_text:?}"
        );
        cx.update(|window, cx| {
            let query = view
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .notes_query
                .clone()
                .unwrap();
            query.update(cx, |field, cx| field.clear(window, cx));
        });
        cx.run_until_parked();

        // 2. Unselected row keeps delete button in the a11y tree and reserves its exact slot width.
        let (unselected_row_bounds, row_focus) = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            let delete_label = cx
                .global::<Settings>()
                .active
                .strings
                .text("annotations.delete");
            assert!(
                tree.contains(delete_label),
                "unselected row delete button must remain reachable for screen readers"
            );
            let viewer = view.read(cx);
            let row_bounds = viewer.note_bounds.get("r1").expect("r1 bounds").0;
            let focus = viewer
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .notes
                .as_ref()
                .unwrap()
                .focuses
                .borrow()
                .get("r1")
                .expect("drawn row r1 focus handle")
                .0
                .clone();
            (row_bounds, focus)
        });

        // Focusing or selecting the row keeps identical row bounds (no layout shift).
        cx.update(|window, cx| {
            window.focus(&row_focus, cx);
            view.update(cx, |viewer, cx| {
                viewer.editor.select(Some("r1".into()));
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(row_focus.contains_focused(window, cx));
            let selected_row_bounds = view.read(cx).note_bounds.get("r1").expect("r1 bounds").0;
            assert_eq!(
                unselected_row_bounds.size, selected_row_bounds.size,
                "showing delete icon on select/focus must not shift row layout"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn row_focus_survives_edits_to_other_annotations_and_keyboard_delete_moves_focus(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("row-focus-stable", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits
                    .import(
                        vec![
                            entity("r1", 0, Kind::Note, json!({"contents": "First note"})),
                            entity("r2", 0, Kind::Note, json!({"contents": "Second note"})),
                        ],
                        "rev-1",
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                // Rebuilding rows does not allocate handles eagerly before rows are drawn.
                let (_, focuses, _) = viewer.note_rows("", cx).unwrap();
                assert!(
                    focuses.borrow().is_empty(),
                    "handles must be allocated lazily on draw"
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Focus r1 and verify it is focused.
        let r1_focus = cx.update(|window, cx| {
            let focus = view
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .notes
                .as_ref()
                .unwrap()
                .focuses
                .borrow()
                .get("r1")
                .expect("drawn r1 focus handle")
                .0
                .clone();
            window.focus(&focus, cx);
            focus
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(r1_focus.contains_focused(window, cx));
        });

        // Edit r2 (triggers a new edit generation and list rebuild); r1 must keep focus.
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits
                .update(
                    "r2",
                    json!({"contents": "Updated second note"})
                        .as_object()
                        .unwrap()
                        .clone(),
                )
                .unwrap();
            viewer.commit_edits(edits, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(
                r1_focus.contains_focused(window, cx),
                "focused row must keep focus when another annotation is edited"
            );
        });

        // Press Delete on r1: r1 is removed and focus moves to neighbour r2.
        cx.simulate_keystrokes("delete");
        cx.run_until_parked();
        let r2_focus = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let viewer = view.read(cx);
            let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
            assert!(edits.get("r1").is_none(), "r1 should be deleted");
            assert!(edits.get("r2").is_some(), "r2 should remain");
            let notes = viewer.tab.sidebar.as_ref().unwrap().notes.as_ref().unwrap();
            let focuses = notes.focuses.borrow();
            assert!(
                !focuses.contains_key("r1"),
                "deleted row handle should be pruned"
            );
            let r2 = focuses
                .get("r2")
                .expect("neighbour r2 focus handle")
                .0
                .clone();
            assert!(
                r2.contains_focused(window, cx),
                "deleting focused r1 must move focus to neighbour r2"
            );
            r2
        });

        // Press Delete on r2 (last remaining row): focus moves to the list filter, not nowhere.
        cx.simulate_keystrokes("delete");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let viewer = view.read(cx);
            let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
            assert!(edits.get("r2").is_none(), "r2 should be deleted");
            assert!(!r2_focus.contains_focused(window, cx));
            let filter_focus = viewer
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .notes_query
                .as_ref()
                .unwrap()
                .focus_handle(cx);
            assert!(
                filter_focus.is_focused(window),
                "deleting the last focused row must move focus to the list filter"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn rtl_comment_in_annotations_panel_renders_wrapped_rows_top_to_bottom(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("rtl-comment-order", cx);
        let words = [
            "ראשון",
            "שני",
            "שלישי",
            "רביעי",
            "חמישי",
            "שישי",
            "שביעי",
            "שמיני",
            "תשיעי",
            "עשירי",
            "אחרון",
        ];
        let hebrew = words.join(" ");
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let mut note = entity(
                    "rtl-note",
                    0,
                    Kind::Note,
                    json!({
                        "contents": hebrew,
                        "replies": [{"author": "Reviewer", "contents": hebrew}],
                    }),
                );
                note.identity.pdf_ref = Some("5 0 R".into());
                edits.import(vec![note], "rev-rtl").unwrap();
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();
        let (_, lines) = crate::ui::bidi_text::capture_painted_lines(|| {
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx)
            });
        });
        // Comment preview (clamped to 3 rows) + reply (unclamped).
        let split = lines
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, line)| line.text.contains(words[0]))
            .map(|(idx, _)| idx)
            .expect(
                "expected both the Hebrew comment preview and Hebrew reply to paint via BidiText",
            );
        let (preview_lines, reply_lines) = lines.split_at(split);
        assert_eq!(preview_lines.len(), 3, "comment preview must stay clamped");
        for (label, group, expect_last) in [
            ("comment preview", preview_lines, false),
            ("reply", reply_lines, true),
        ] {
            assert!(
                group.len() >= 3,
                "{label}: expected at least 3 wrapped rows, got {group:#?}"
            );
            for pair in group.windows(2) {
                assert!(
                    pair[0].y < pair[1].y,
                    "{label}: rows must advance top-to-bottom: {group:#?}"
                );
            }
            assert!(
                group[0].text.contains(words[0]),
                "{label}: row 0 (smallest y) must hold the first Hebrew word: {group:#?}"
            );
            assert!(
                !group[0].text.contains(*words.last().unwrap()),
                "{label}: row 0 must not hold the last Hebrew word: {group:#?}"
            );
            let first_positions: Vec<usize> = group
                .iter()
                .map(|line| {
                    words
                        .iter()
                        .position(|w| line.text.contains(w))
                        .unwrap_or_else(|| panic!("{label}: unexpected row text {:?}", line.text))
                })
                .collect();
            for pair in first_positions.windows(2) {
                assert!(
                    pair[0] < pair[1],
                    "{label}: words must progress in reading order across rows: {first_positions:?} ({group:#?})"
                );
            }
            if expect_last {
                assert!(
                    group.last().unwrap().text.contains(*words.last().unwrap()),
                    "{label}: bottom row (largest y) must hold the last Hebrew word: {group:#?}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn comments_panel_controls_stay_stable_across_every_frame_on_page_turn(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("comments-every-frame", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let selectors = ["notes-filter-slot"];
        let frames = crate::ui::kept::assert_stable_across_frames(cx, &selectors, |cx| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.run_action(
                        crate::shell::commands::Action::NextPage,
                        crate::shell::commands::Origin::Toolbar,
                        window,
                        cx,
                    );
                });
            });
        });
        assert!(
            frames[0][0] && frames.last().unwrap()[0],
            "expected Comments filter control present across every frame: {frames:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn deleting_from_annotation_list_offers_undo_toast_and_restores_annotation(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("delete-undo-toast", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let mut locked = entity("locked", 0, Kind::Note, json!({"contents": "Locked"}));
                locked.fields.insert("readOnly".into(), json!(true));
                edits
                    .import(
                        vec![
                            entity("alpha", 0, Kind::Note, json!({"contents": "Alpha"})),
                            entity("beta", 0, Kind::Note, json!({"contents": "Beta"})),
                            locked,
                        ],
                        "rev-1",
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();

        let removed_toast = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| {
                view.read(cx)
                    .collect_toasts("tab-1", &view, cx)
                    .into_iter()
                    .find(|t| t.id.as_ref() == "viewer-annotation-removed-tab-1")
            })
        };

        assert!(removed_toast(cx).is_none());

        // Deleting a note from the list emits "Note deleted" with an Undo action.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.delete_note("alpha", window, cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let edits = view
                .read(cx)
                .document
                .as_ref()
                .unwrap()
                .edits
                .as_ref()
                .unwrap();
            assert!(edits.get("alpha").is_none(), "alpha should be deleted");
        });
        let toast = removed_toast(cx).expect("Undo toast emitted after list deletion");
        assert_eq!(toast.title.as_ref(), "Note deleted");
        assert_eq!(toast.tone, crate::ui::ToastTone::Info);
        assert_eq!(toast.actions.len(), 1);
        assert_eq!(toast.actions[0].label.as_ref(), "Undo");
        let first_rev = toast.revision;

        // Clicking Undo restores the annotation and clears the toast.
        let undo_click = toast.actions[0].on_click.clone();
        cx.update(|window, cx| undo_click(window, cx));
        cx.run_until_parked();
        cx.read(|cx| {
            let edits = view
                .read(cx)
                .document
                .as_ref()
                .unwrap()
                .edits
                .as_ref()
                .unwrap();
            assert!(edits.get("alpha").is_some(), "Undo must restore alpha");
        });
        assert!(
            removed_toast(cx).is_none(),
            "toast must clear after clicking Undo"
        );

        // Two consecutive deletions bump the revision; a later unrelated edit suppresses the stale Undo toast.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.delete_note("alpha", window, cx));
        });
        let second_rev = removed_toast(cx).expect("second toast").revision;
        assert!(second_rev > first_rev);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.delete_note("beta", window, cx));
        });
        let third_rev = removed_toast(cx).expect("third toast").revision;
        assert!(third_rev > second_rev);

        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits
                .create(Kind::Note, 0, json!({"contents": "Fresh"}))
                .unwrap();
            viewer.commit_edits(edits, cx);
        });
        assert!(
            removed_toast(cx).is_none(),
            "a newer edit must suppress the previous removal Undo toast"
        );

        // Attempting to delete a read-only annotation does not emit an Undo toast.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.delete_note("locked", window, cx));
        });
        assert!(
            removed_toast(cx).is_none(),
            "failed delete of read-only annotation must not emit Undo toast"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn filtered_search_shows_shown_of_total_for_many_annotations(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("filter-3-of-40", cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let (_, mut edits) = v.edit_snapshot().unwrap();
                let notes: Vec<Entity> = (0..40)
                    .map(|i| {
                        let contents = if i < 3 {
                            format!("Target item {i}")
                        } else {
                            format!("Other item {i}")
                        };
                        entity(
                            &format!("n-{i}"),
                            0,
                            Kind::Note,
                            json!({"contents": contents}),
                        )
                    })
                    .collect();
                edits.import(notes, "rev-1").unwrap();
                v.commit_edits(edits, cx);
                v.toggle_sidebar(window, cx);
                v.show_sidebar_panel(Panel::Annotations, window, cx);
                let field = v
                    .tab
                    .sidebar
                    .as_mut()
                    .unwrap()
                    .notes_filter(cx)
                    .read(cx)
                    .field()
                    .clone();
                window.focus(&field.focus_handle(cx), cx);
            });
        });
        cx.simulate_input("Target");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(tree.contains("3 of 40"), "expected '3 of 40' in {tree}");
            assert!(!tree.contains("(3)"), "must not show '(3)' while filtering");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn delete_key_after_clicking_list_row_offers_undo_toast_and_restores_annotation(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("delete-key-undo-toast", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits
                    .import(
                        vec![
                            entity(
                                "alpha",
                                0,
                                Kind::Note,
                                json!({"contents": "Alpha", "rect": [80.0, 600.0, 100.0, 620.0]}),
                            ),
                            entity(
                                "beta",
                                0,
                                Kind::Note,
                                json!({"contents": "Beta", "rect": [120.0, 600.0, 140.0, 620.0]}),
                            ),
                        ],
                        "rev-1",
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();

        let removed_toast = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| {
                view.read(cx)
                    .collect_toasts("tab-1", &view, cx)
                    .into_iter()
                    .find(|t| t.id.as_ref() == "viewer-annotation-removed-tab-1")
            })
        };

        // Clicking a list row selects it and focuses the document; pressing Delete or Backspace
        // must still emit "Note deleted · Undo" and restore the annotation when Undo runs.
        for (id, key) in [("alpha", "delete"), ("beta", "backspace")] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.activate_note_row(id.to_owned(), false, window, cx);
                });
            });
            cx.run_until_parked();
            cx.simulate_keystrokes(key);
            cx.run_until_parked();

            cx.read(|cx| {
                let edits = view
                    .read(cx)
                    .document
                    .as_ref()
                    .unwrap()
                    .edits
                    .as_ref()
                    .unwrap();
                assert!(edits.get(id).is_none(), "{id} must be deleted by {key}");
            });
            let toast = removed_toast(cx).unwrap_or_else(|| {
                panic!("{key} after clicking list row {id} must emit Undo toast")
            });
            assert_eq!(toast.title.as_ref(), "Note deleted");
            assert_eq!(toast.actions.len(), 1);
            assert_eq!(toast.actions[0].label.as_ref(), "Undo");

            let undo = toast.actions[0].on_click.clone();
            cx.update(|window, cx| undo(window, cx));
            cx.run_until_parked();
            cx.read(|cx| {
                let edits = view
                    .read(cx)
                    .document
                    .as_ref()
                    .unwrap()
                    .edits
                    .as_ref()
                    .unwrap();
                assert!(
                    edits.get(id).is_some(),
                    "Undo toast must restore {id} after {key}"
                );
            });
            assert!(removed_toast(cx).is_none());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn stale_undo_toast_cannot_reverse_another_panes_deletion(cx: &mut gpui::TestAppContext) {
        use crate::pilot_edit::NoteDraft;

        let (views, cx) = crate::viewport::tab::tests::linked(cx, "stale-annotation-undo");
        let (a, b, shared, dir) = cx.read(|cx| {
            let v = views.read(cx);
            (v.a.clone(), v.b.clone(), v.shared.clone(), v.dir.clone())
        });
        let ids = a.update(cx, |viewer, cx| {
            let (doc, mut edits) = viewer.edit_snapshot().unwrap();
            for (x, text) in [(100., "Alpha"), (320., "Beta")] {
                let mut note = NoteDraft::sticky(0, doc.pages[0], [x, 680.], "#f59e0b").unwrap();
                note.text = text.into();
                edits.accept_sticky(note).unwrap();
            }
            let ids: Vec<_> = edits.live().map(|e| e.identity.id.clone()).collect();
            viewer.commit_edits(edits, cx);
            ids
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| viewer.delete_note(&ids[0], window, cx));
        });
        cx.run_until_parked();
        let undo = cx.read(|cx| {
            a.read(cx)
                .collect_toasts("tab-a", &a, cx)
                .into_iter()
                .find(|t| t.id.as_ref() == "viewer-annotation-removed-tab-a")
                .unwrap()
                .actions[0]
                .on_click
                .clone()
        });
        cx.update(|window, cx| {
            b.update(cx, |viewer, cx| viewer.delete_note(&ids[1], window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let edits = shared.read(cx).edits.as_ref().unwrap();
            assert_eq!(edits.live().count(), 0);
            assert!(edits.can_undo());
            let generation = edits.generation();
            undo(window, cx);
            let edits = shared.read(cx).edits.as_ref().unwrap();
            assert_eq!(
                edits.live().count(),
                0,
                "stale Undo restored the other pane's note"
            );
            assert_eq!(edits.generation(), generation);
            assert!(a.read(cx).controls.undo_notice.is_none());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn undo_toast_handles_open_note_and_stays_when_busy_picture_blocks_undo(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::pilot_edit::NoteDraft;

        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("undo-toast-open-note-picture", cx);
        let (id_a, id_b) = cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().unwrap().pages[0];
                let mut a = NoteDraft::sticky(0, page, [100., 680.], "#f59e0b").unwrap();
                a.text = "Alpha".into();
                let mut b = NoteDraft::sticky(0, page, [320., 680.], "#3b82f6").unwrap();
                b.text = "Beta".into();
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.accept_sticky(a).unwrap();
                edits.accept_sticky(b).unwrap();
                let notes: Vec<String> = edits
                    .live()
                    .filter(|e| e.kind == Kind::Note)
                    .map(|e| e.identity.id.clone())
                    .collect();
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                (notes[0].clone(), notes[1].clone())
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let removed_toast = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| {
                view.read(cx)
                    .collect_toasts("tab-1", &view, cx)
                    .into_iter()
                    .find(|t| t.id.as_ref() == "viewer-annotation-removed-tab-1")
            })
        };

        // 1. Delete alpha, open beta and type unsaved text, then click Undo on the toast.
        // Because deleting an annotation is an in-memory annotation step, Undo restores alpha,
        // clears the toast, and preserves beta's open unsaved sticky note.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.delete_note(&id_a, window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.activate_note_row(id_b.clone(), true, window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.simulate_input(" unsaved");
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(
                view.read(cx).shared().unwrap().read(cx).has_open_note(),
                "beta draft must have unsaved local changes"
            );
        });

        let toast = removed_toast(cx).expect("Undo toast before open-note click");
        let undo = toast.actions[0].on_click.clone();
        cx.update(|window, cx| undo(window, cx));
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
            assert!(
                edits.get(&id_a).is_some(),
                "alpha must be restored by Undo toast while beta has unsaved edits"
            );
            assert_eq!(
                viewer.editor.note_draft(cx).map(|draft| draft.text),
                Some("Beta unsaved".to_owned()),
                "beta's open unsaved sticky note must stay intact after Undo"
            );
        });
        assert!(removed_toast(cx).is_none());
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.cancel_note(window, cx));
        });
        cx.run_until_parked();

        // 2. Delete alpha again, start placing a picture (picker pending => editor busy),
        // and click Undo on the toast: Undo cannot run yet, so the toast must stay visible
        // until the picture placement is cancelled and the user clicks Undo again.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.delete_note(&id_a, window, cx));
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| viewer.pick_image(cx));
        });
        cx.run_until_parked();
        assert!(cx.did_prompt_for_paths(), "picture picker must be active");

        let toast = removed_toast(cx).expect("Undo toast before picture-blocked click");
        let undo = toast.actions[0].on_click.clone();
        cx.update(|window, cx| undo(window, cx));
        cx.run_until_parked();
        cx.read(|cx| {
            let edits = view
                .read(cx)
                .document
                .as_ref()
                .unwrap()
                .edits
                .as_ref()
                .unwrap();
            assert!(
                edits.get(&id_a).is_none(),
                "alpha stays deleted while pending picture picker blocks Undo"
            );
        });
        let still_there = removed_toast(cx)
            .expect("Undo toast must not disappear when a pending picture blocks Undo");

        cx.simulate_path_prompt_response(|_| None);
        cx.run_until_parked();
        let retry_undo = still_there.actions[0].on_click.clone();
        cx.update(|window, cx| retry_undo(window, cx));
        cx.run_until_parked();
        cx.read(|cx| {
            let edits = view
                .read(cx)
                .document
                .as_ref()
                .unwrap()
                .edits
                .as_ref()
                .unwrap();
            assert!(
                edits.get(&id_a).is_some(),
                "alpha must be restored once the picture picker is cancelled"
            );
        });
        assert!(removed_toast(cx).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn export_current_open_note_once_and_filter_on_its_live_text(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("export-open-note", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let saved = entity(
                    "r1",
                    0,
                    Kind::Note,
                    json!({
                        "contents": "Version",
                        "position": {"left":0.2,"top":0.2,"width":0.05,"height":0.05}
                    }),
                );
                edits.import(vec![saved], "rev-1").unwrap();
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert_eq!(viewer.annotations_to_take_out(cx)[0].note, "Version");
                viewer.activate_note_row("r1".into(), true, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let editor = &view.read(cx).editor;
            assert_eq!(editor.sticky_draft().unwrap().id(), "r1");
            assert!(editor.draft_focus(cx).unwrap().is_focused(window));
        });
        assert!(cx.debug_bounds("note-window").is_some());
        cx.simulate_input(" corrected");
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            assert_eq!(
                viewer.editor.note_draft(cx).unwrap().text,
                "Version corrected"
            );
            viewer.take_out_annotations(TakeOut::Copy, cx);
            let copied = cx.read_from_clipboard().unwrap().text().unwrap();
            assert_eq!(copied, "Version corrected\np. 1");
            assert_eq!(viewer.note_rows("corrected", cx).unwrap().0.len(), 1);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn deleting_open_sticky_note_from_list_keeps_focus_on_neighbor_row(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("delete-open-sticky-focus", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits
                    .import(
                        vec![
                            entity("r1", 0, Kind::Note, json!({"contents": "First open note"})),
                            entity("r2", 0, Kind::Note, json!({"contents": "Second note"})),
                        ],
                        "rev-1",
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.activate_note_row("r1".to_owned(), true, window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        // Focus list row r1 while its sticky note draft is open, then press Delete.
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let viewer = view.read(cx);
            assert!(
                viewer
                    .editor
                    .sticky_draft()
                    .is_some_and(|draft| draft.id() == "r1"),
                "r1 sticky note must be open"
            );
            let r1_focus = viewer
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .notes
                .as_ref()
                .unwrap()
                .focuses
                .borrow()
                .get("r1")
                .expect("r1 row focus handle")
                .0
                .clone();
            window.focus(&r1_focus, cx);
        });
        cx.simulate_keystrokes("delete");
        cx.run_until_parked();

        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let viewer = view.read(cx);
            let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
            assert!(edits.get("r1").is_none(), "r1 must be deleted");
            assert!(viewer.editor.sticky_draft().is_none(), "r1 draft closed");
            let r2 = viewer
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .notes
                .as_ref()
                .unwrap()
                .focuses
                .borrow()
                .get("r2")
                .expect("r2 row focus handle")
                .0
                .clone();
            assert!(
                r2.contains_focused(window, cx),
                "deleting a focused list row whose sticky note is open must move focus to neighbour r2"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn filtered_count_formats_large_numbers_speaks_politely_and_hides_zero_of_zero(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("filter-count-large-and-empty", cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                let field = viewer
                    .tab
                    .sidebar
                    .as_mut()
                    .unwrap()
                    .notes_filter(cx)
                    .read(cx)
                    .field()
                    .clone();
                window.focus(&field.focus_handle(cx), cx);
            });
        });

        // Empty document shows "(0)" so the search field keeps its width, and typing in the
        // filter box must still never display "0 of 0".
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let nodes = crate::ui::a11y_nodes(window);
            assert!(
                nodes.values().any(|node| {
                    node["element_id"] == "Name(\"notes-count\")" && node["aria"]["label"] == "(0)"
                }),
                "expected '(0)' on notes-count when empty"
            );
        });
        let empty_filter_width = cx.debug_bounds("notes-filter-slot").unwrap().size.width;
        cx.simulate_input("missing");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(
                !tree.contains("0 of 0"),
                "empty document filter must not render '0 of 0': {tree}"
            );
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits
                    .import(
                        vec![entity("n-0", 0, Kind::Note, json!({"contents": "One"}))],
                        "rev-0",
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                let field = viewer.tab.sidebar.as_mut().unwrap().notes_filter(cx);
                field.update(cx, |f, cx| f.clear(window, cx));
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            cx.debug_bounds("notes-filter-slot").unwrap().size.width,
            empty_filter_width,
            "notes filter width must not change between (0) and (1)"
        );

        // Large document: thousands separators for both unfiltered "(1,005)" and filtered
        // "3 of 1,005", with a distinct filtered live-status element id.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let notes: Vec<Entity> = (0..1005)
                    .map(|i| {
                        let contents = if i < 3 {
                            format!("Needle item {i}")
                        } else {
                            format!("Other item {i}")
                        };
                        entity(
                            &format!("n-{i}"),
                            0,
                            Kind::Note,
                            json!({"contents": contents}),
                        )
                    })
                    .collect();
                edits.import(notes, "rev-1").unwrap();
                viewer.commit_edits(edits, cx);
                let field = viewer.tab.sidebar.as_mut().unwrap().notes_filter(cx);
                field.update(cx, |f, cx| f.clear(window, cx));
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let nodes = crate::ui::a11y_nodes(window);
            assert!(
                nodes.values().any(|node| {
                    node["element_id"] == "Name(\"notes-count\")"
                        && node["aria"]["label"] == "(1,005)"
                        && node["aria"]["role"] == "Status"
                }),
                "expected formatted unfiltered count '(1,005)' on notes-count"
            );
            view.update(cx, |viewer, cx| {
                let field = viewer
                    .tab
                    .sidebar
                    .as_mut()
                    .unwrap()
                    .notes_filter(cx)
                    .read(cx)
                    .field()
                    .clone();
                window.focus(&field.focus_handle(cx), cx);
            });
        });

        cx.simulate_input("Needle");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let nodes = crate::ui::a11y_nodes(window);
            assert!(
                nodes.values().any(|node| {
                    node["element_id"] == "Name(\"notes-count-filtered\")"
                        && node["aria"]["label"] == "3 of 1,005"
                        && node["aria"]["value"] == "3 of 1,005"
                        && node["aria"]["role"] == "Status"
                }),
                "expected formatted polite filtered count '3 of 1,005' on notes-count-filtered"
            );
        });
        assert_eq!(notes_count_voice(true, 3), Voice::Status);
        assert_eq!(notes_count_voice(true, 0), Voice::Quiet);
        assert_eq!(notes_count_voice(false, 3), Voice::Quiet);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn unreadable_page_still_lists_other_pages_enables_editing_and_names_the_page(
        cx: &mut gpui::TestAppContext,
    ) {
        let stream = concat!(
            "{\"format\":\"evb-pdf-annotation-parse\",\"schemaVersion\":1,\"unreadablePages\":[1]}\n",
            "{\"entries\":[{\"kind\":\"note\",\"objectNumber\":5,\"generationNumber\":0,\"name\":\"good-page-note\",\"pageIndex\":0,\"contents\":\"Readable note on page one\",\"position\":{\"x\":0.1,\"y\":0.2},\"color\":\"#ffeb3b\",\"open\":false}]}\n",
        );
        let (entities, inventory) = crate::pilot_edit::kinds::parse_bounded_stream(
            std::io::Cursor::new(stream.as_bytes()),
            2,
            crate::pilot_edit::MAX_ANNOTATION_RECORDS,
            &crate::jobs::Stop::default(),
        )
        .expect("partial stream must succeed when only page 2 is unreadable");
        assert_eq!(entities.len(), 1);
        assert_eq!(entities[0].identity.id, "good-page-note");
        assert!(!inventory.complete);
        assert_eq!(
            inventory.omissions,
            vec![InventoryOmission::UnreadablePages]
        );
        assert_eq!(inventory.unreadable_pages, vec![1]);
        assert_eq!(inventory.scanned_page_count, 1);

        let (_tab_dir, view, cx) = crate::viewport::tab::tests::editable_tab("unreadable-ui", cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.import(entities.clone(), "rev-partial").unwrap();
                edits.set_inventory(inventory.clone());
                let before = edits.generation();
                assert!(edits.remove("good-page-note").is_err());
                assert!(
                    edits
                        .change_selection([(
                            "good-page-note",
                            crate::pilot_edit::AnnotationEdit::Delete
                        )])
                        .is_err()
                );
                assert_eq!(edits.generation(), before);
                assert!(edits.get("good-page-note").is_some());
                viewer.commit_edits(edits, cx);
                let request = json!({"stableKey": "good-page-note"});
                assert!(
                    viewer
                        .agent_action(
                            "annotation.delete",
                            request.as_object().unwrap(),
                            false,
                            window,
                            cx
                        )
                        .is_err()
                );
                assert!(
                    viewer
                        .document
                        .as_ref()
                        .unwrap()
                        .edits
                        .as_ref()
                        .unwrap()
                        .ready()
                );
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(tree.contains("notes-inventory-incomplete"), "{tree}");
            assert!(
                !tree.contains("notes-retry")
                    && tree.contains("page \u{2068}2\u{2069} could not be read"),
                "expected unreadable page number in notice: {tree}"
            );
            assert!(
                tree.contains("Readable note on page one"),
                "other readable page's comment must still be listed: {tree}"
            );
        });
        let many = [0, 2, 4, 6, 8, 10, 12, 14, 16];
        assert_eq!(
            format_unreadable_pages(&many, true),
            "1, 3, 5, 7, 9, 11, 13, 15 … (9)"
        );
        assert!(format_unreadable_pages(&many, false).ends_with(", 17"));
        assert_eq!(
            format_unreadable_pages(&[1, 3, 4, 5], true),
            "2, 4\u{2013}6"
        );
        let _ = std::fs::remove_dir_all(_tab_dir);
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn unreadable_page_reads_partial_inventory_through_real_engine() {
        let dir = crate::store::testing::scratch("unreadable-page-engine");
        let path = dir.join("partial.pdf");
        // Page 1 has a readable note; page 2 has an unreadable /Annots value.
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        let objects = [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 200] >>\nendobj\n",
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /Annots [5 0 R] >>\nendobj\n",
            "4 0 obj\n<< /Type /Page /Parent 2 0 R /Annots 42 >>\nendobj\n",
            "5 0 obj\n<< /Type /Annot /Subtype /Text /Rect [20 20 40 40] /NM (good-page-note) /Contents (Readable note on page one) >>\nendobj\n",
        ];
        for obj in objects {
            offsets.push(pdf.len());
            pdf.push_str(obj);
        }
        let xref = pdf.len();
        pdf.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objects.len() + 1
        ));
        for offset in offsets {
            pdf.push_str(&format!("{offset:010} 00000 n \n"));
        }
        pdf.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        ));
        std::fs::write(&path, pdf.as_bytes()).unwrap();

        let (entities, _, inventory, _metadata) = crate::pilot_edit::kinds::read_inventory(
            &path,
            2,
            1,
            &crate::jobs::Stop::default(),
            crate::pilot_edit::MAX_ANNOTATION_RECORDS,
        )
        .expect("partial read must succeed when only page 2 is unreadable");
        assert_eq!(entities.len(), 1);
        assert_eq!(entities[0].identity.id, "good-page-note");
        assert!(!inventory.complete);
        assert_eq!(
            inventory.omissions,
            vec![InventoryOmission::UnreadablePages]
        );
        assert_eq!(inventory.unreadable_pages, vec![1]);
        assert_eq!(inventory.scanned_page_count, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn inline_keys_refuse_wrong_targets_and_stale_names(cx: &mut gpui::TestAppContext) {
        let indirect = json!({"kind":"note","name":"ordinary","pageIndex":0,"contents":"untouched","position":{"x":0.2,"y":0.3},"objectNumber":5,"generationNumber":0});
        let inline = json!({"kind":"note","name":"5 0 R","pageIndex":1,"contents":"inline","position":{"x":0.2,"y":0.3},"inlineKey":"inline:1:0","readOnly":true});
        let read = |rows: Value| {
            let data = format!(
                "{}\n{}\n",
                json!({"format":"evb-pdf-annotation-parse","schemaVersion":1}),
                json!({"entries":rows})
            );
            kinds::parse_bounded_stream(
                std::io::Cursor::new(data),
                2,
                10,
                &crate::jobs::Stop::default(),
            )
        };
        assert!(read(json!([indirect, indirect])).is_err());
        for rows in [json!([indirect, inline]), json!([inline, indirect])] {
            let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("inline-keys", cx);
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let (entities, _) = read(rows).unwrap();
                    let (_, mut edits) = viewer.edit_snapshot().unwrap();
                    edits.import(entities.clone(), "initial").unwrap();
                    viewer.commit_edits(edits, cx);
                    let crate::viewport::agent::Run::Done(reply) = viewer
                        .agent_action(
                            "annotation.list_notes",
                            &serde_json::Map::new(),
                            false,
                            window,
                            cx,
                        )
                        .unwrap()
                    else {
                        panic!()
                    };
                    let notes = reply["notes"].as_array().unwrap();
                    let direct = notes.iter().find(|n| n["id"] == "5 0 R").unwrap();
                    assert_eq!(direct["readOnly"], true);
                    assert_eq!(direct["source"], "pdf");
                    assert!(direct["saveMode"].is_null());
                    let key = &notes.iter().find(|n| n["id"] == "ordinary").unwrap()["stableKey"];
                    for bad in [json!("5 0 R"), direct["stableKey"].clone()] {
                        for op in ["annotation.update_note", "annotation.delete"] {
                            let request = json!({"stableKey":bad,"text":"changed"});
                            assert!(
                                viewer
                                    .agent_action(
                                        op,
                                        request.as_object().unwrap(),
                                        false,
                                        window,
                                        cx
                                    )
                                    .is_err()
                            );
                        }
                    }
                    let (_, mut edits) = viewer.edit_snapshot().unwrap();
                    assert_eq!(
                        edits.get("ordinary").unwrap().fields["contents"],
                        "untouched"
                    );
                    edits.apply_pages_for_test(
                        crate::history::pages::PageMap::reorder(&[1, 0]).unwrap(),
                        entities,
                    );
                    viewer.commit_edits(edits, cx);
                    for bad in [key.clone(), json!("ordinary")] {
                        let request = json!({"stableKey":bad});
                        assert!(
                            viewer
                                .agent_action(
                                    "annotation.delete",
                                    request.as_object().unwrap(),
                                    false,
                                    window,
                                    cx
                                )
                                .is_err()
                        );
                    }
                })
            });
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[gpui::test]
    fn inline_page_list_comment_shows_on_page_and_in_list_as_read_only(
        cx: &mut gpui::TestAppContext,
    ) {
        let stream = concat!(
            "{\"format\":\"evb-pdf-annotation-parse\",\"schemaVersion\":1}\n",
            "{\"entries\":[{\"kind\":\"note\",\"inlineKey\":\"inline:0:0\",\"readOnly\":true,\"name\":\"inline-direct-note\",\"pageIndex\":0,\"contents\":\"Direct comment in page list\",\"position\":{\"x\":0.1,\"y\":0.2},\"color\":\"#ffeb3b\",\"open\":false,\"author\":\"Alice\"}]}\n",
        );
        let (entities, inventory) = crate::pilot_edit::kinds::parse_bounded_stream(
            std::io::Cursor::new(stream.as_bytes()),
            1,
            crate::pilot_edit::MAX_ANNOTATION_RECORDS,
            &crate::jobs::Stop::default(),
        )
        .expect("parsing inline /Text annotation must succeed");
        assert!(inventory.complete);
        assert_eq!(entities.len(), 1);
        let inline = &entities[0];
        assert_eq!(inline.kind, Kind::Note);
        assert_eq!(inline.identity.id, "inline-direct-note");
        assert_eq!(inline.identity.pdf_ref, None);
        assert_eq!(
            inline.fields.get("contents").and_then(Value::as_str),
            Some("Direct comment in page list")
        );
        assert!(crate::pilot_edit::locked(inline));
        assert!(!crate::pilot_edit::kinds::movable(inline));

        let found_row = row(inline, &Strings::default());
        assert_eq!(found_row.text, "Direct comment in page list");
        assert!(!found_row.deletable);

        let (_tab_dir, view, cx) = crate::viewport::tab::tests::editable_tab("inline-ui", cx);
        cx.simulate_accessibility_activation();
        let id = inline.identity.id.clone();
        let page_index = inline.page_index;
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.import(entities.clone(), "rev-inline").unwrap();
                assert_eq!(edits.saved_count(), 1);
                assert!(
                    edits
                        .note_icons_on(page_index)
                        .any(|note| note.identity.id == id)
                );
                assert_eq!(
                    edits
                        .update(
                            &id,
                            json!({"contents": "Changed"}).as_object().unwrap().clone(),
                        )
                        .unwrap_err()
                        .code,
                    "read-only"
                );
                assert_eq!(edits.remove(&id).unwrap_err().code, "read-only");
                assert_eq!(edits.move_by(&id, 0.1, 0.1).unwrap_err().code, "read-only");
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(
                tree.contains("Direct comment in page list"),
                "inline comment must appear in Annotations list: {tree}"
            );
            view.update(cx, |viewer, cx| {
                viewer.activate_note_row(id.clone(), true, window, cx);
                let controls = viewer.style_controls(cx).expect("read-only popup opens");
                assert!(controls.read_only);
                assert!(!controls.has_color);
            });
        });
        let _ = std::fs::remove_dir_all(_tab_dir);
    }

    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn inline_page_list_comment_reads_through_real_engine(cx: &mut gpui::TestAppContext) {
        use crate::pilot_edit::{PageOp, PilotEdit};
        use crate::viewport::agent::Run;
        let dir = crate::store::testing::scratch("inline-annot-engine");
        let path = dir.join("inline-note.pdf");
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        let objects = [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 200] >>\nendobj\n",
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /Annots [<< /Type /Annot /Subtype /Text /Rect [20 140 40 160] /NM (inline-direct-note) /Contents (Direct comment in page list) /T (Alice) >>] >>\nendobj\n",
            "4 0 obj\n<< /Type /Page /Parent 2 0 R /Annots [5 0 R] >>\nendobj\n",
            "5 0 obj\n<< /Type /Annot /Subtype /Text /Rect [20 140 40 160] /NM (ordinary) /Contents (Indirect note) >>\nendobj\n",
        ];
        for obj in objects {
            offsets.push(pdf.len());
            pdf.push_str(obj);
        }
        let xref = pdf.len();
        pdf.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objects.len() + 1
        ));
        for offset in offsets {
            pdf.push_str(&format!("{offset:010} 00000 n \n"));
        }
        pdf.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        ));
        std::fs::write(&path, pdf.as_bytes()).unwrap();

        let (entities, _, inventory, _metadata) = crate::pilot_edit::kinds::read_inventory(
            &path,
            2,
            1,
            &crate::jobs::Stop::default(),
            crate::pilot_edit::MAX_ANNOTATION_RECORDS,
        )
        .expect("reading inline /Text annotation must succeed");
        assert!(inventory.complete);
        assert_eq!(entities.len(), 2);
        assert_eq!(entities[0].kind, Kind::Note);
        assert_eq!(entities[0].identity.id, "inline-direct-note");
        assert_eq!(entities[0].identity.pdf_ref, None);
        assert!(crate::pilot_edit::locked(&entities[0]));

        let revision = crate::engine::file_revision(&path).unwrap();
        let store = crate::store::Store::open(&dir.join("store")).unwrap();
        let mut edits = PilotEdit::new(path, Some(store));
        edits.import(entities, &revision).unwrap();
        let page = crate::layout::PageBox {
            view_box: [0., 0., 200., 200.],
            rotation: 0,
            user_unit: 1.,
        };
        let move_page = PageOp::Move {
            pages: vec![1],
            insert_at: 0,
        };
        let ticket = edits
            .begin_pages(move_page, &revision, [page; 2].into())
            .unwrap();
        edits.finish_pages(ticket.run()).unwrap();
        assert_ne!(edits.bytes(), 0);

        let (tab_dir, view, cx) = crate::viewport::tab::tests::editable_tab("moved-notes", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.commit_edits(edits, cx);
                let Run::Done(reply) = viewer
                    .agent_action(
                        "annotation.list_notes",
                        &serde_json::Map::new(),
                        false,
                        window,
                        cx,
                    )
                    .unwrap()
                else {
                    panic!("expected notes");
                };
                let notes = reply["notes"].as_array().unwrap();
                let moved = notes.iter().find(|note| note["id"] == "ordinary").unwrap();
                assert_eq!(moved["pageIndex"], 0);
                let key = &moved["stableKey"];
                let id = &moved["annotationId"];
                let mut focus = |request: Value| {
                    viewer.agent_action(
                        "annotation.focus",
                        request.as_object().unwrap(),
                        false,
                        window,
                        cx,
                    )
                };
                assert!(focus(json!({"annotationId": id})).is_err());
                assert!(
                    focus(json!({"stableKey": key, "annotationId": "inline-direct-note"})).is_err()
                );
                let Run::Done(focused) =
                    focus(json!({"stableKey": key, "annotationId": id})).unwrap()
                else {
                    panic!("expected focused note");
                };
                assert_eq!(focused["comment"]["stableKey"], *key);
                assert_eq!(focused["comment"]["text"], "Indirect note");
            });
        });
        let _ = std::fs::remove_dir_all(tab_dir);
        let _ = std::fs::remove_dir_all(dir);
    }
}
