//! The annotations panel (ED-38): the predecessor's comments list
//! (`PdfAnnotationCommentsList.vue`) in the sidebar's Annotations tab.
//!
//! Live annotations are ordered by page, creation time, then source order
//! (`compareAnnotationCommentSummaries`). Each row shows its kind, page, colour
//! chip, shape style preview (for shapes without text), text, author, formatted
//! timestamp, replies, and search-match highlights. Edits keep the list's scroll
//! position while changing the filter resets it to the top.
use super::{Viewer, tab::Panel};
use crate::{
    field::Field,
    history::annotations::{Entity, Kind},
    pilot_edit::{InventoryOmission, kinds},
    shell::{
        catalog::Strings,
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::tokens,
};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, Focusable, FontWeight, HighlightStyle, ListAlignment,
    ListState, Pixels, Role, StyledText, canvas, div, list, prelude::*, px, rgba,
};
use serde_json::{Value, json};
use std::{ops::Range, rc::Rc};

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
    author: String,
    created_at_ms: i64,
    display_ms: Option<i64>,
    source_index: usize,
    replies: Vec<(String, String)>,
    deletable: bool,
}

/// One preparation per document, edit generation, filter and language.
/// Selection is painted by the row renderer and leaves scroll and layout intact.
pub(super) struct NoteList {
    document: gpui::EntityId,
    generation: u64,
    query: String,
    language: usize,
    rows: Rc<Vec<Row>>,
    state: ListState,
}

impl Row {
    // Selection only changes the border. Keep it out of the list's layout key
    // so a press on a scrolled row doesn't jump back to the top.
    fn selected(&self, selection: Option<&str>) -> bool {
        selection == Some(self.id.as_str())
    }

    /// The card is one action. Its painted text and replies are not
    /// separate accessibility nodes, including the lines hidden by clamping.
    fn accessible_name(&self, heading: &str, time_label: &str) -> String {
        let mut name = heading.to_owned();
        for part in [self.text.as_str(), self.author.as_str(), time_label]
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
        format!("{raw}T00:00:00Z")
    } else {
        raw.to_owned()
    };
    let instant = iso
        .parse::<jiff::Timestamp>()
        .or_else(|_| format!("{iso}Z").parse())
        .ok()?;
    // Early Next saves used the epoch as the writer's missing modification date.
    (instant != jiff::Timestamp::UNIX_EPOCH).then(|| instant.as_millisecond())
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

/// Case-insensitive byte ranges in `text` matching `query` (for `StyledText` highlights).
pub(crate) fn match_byte_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() || text.is_empty() {
        return Vec::new();
    }
    // Map each lowercased character back to its original UTF-8 byte span so
    // non-ASCII scripts (RTL Hebrew/Arabic/Syriac, Cyrillic, Greek) never
    // slice mid-codepoint.
    let mut lowered = String::with_capacity(text.len());
    let mut map: Vec<(usize, usize)> = Vec::new();
    for (orig_start, ch) in text.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        for low in ch.to_lowercase() {
            let low_len = low.len_utf8();
            lowered.push(low);
            for _ in 0..low_len {
                map.push((orig_start, orig_end));
            }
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

fn highlighted_text(text: String, query: &str, highlight_bg: u32) -> AnyElement {
    let ranges = match_byte_ranges(&text, query);
    if ranges.is_empty() {
        return text.into_any_element();
    }
    let style = HighlightStyle {
        background_color: Some(rgba(highlight_bg).into()),
        ..Default::default()
    };
    let runs: Vec<(Range<usize>, HighlightStyle)> =
        ranges.into_iter().map(|r| (r, style)).collect();
    StyledText::new(text)
        .with_highlights(runs)
        .into_any_element()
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

fn shape_style(entity: &Entity, text: &str) -> Option<ShapeStyle> {
    if entity.kind != Kind::Shape || !text.is_empty() {
        return None;
    }
    let stroke_color = kinds::rgb(entity.fields.get("strokeColor"));
    let fill_color = entity
        .fields
        .get("fillColor")
        .filter(|v| v.as_str() != Some("transparent"))
        .and_then(|v| kinds::rgb(Some(v)));
    let stroke_width_tenths = entity
        .fields
        .get("strokeWidth")
        .and_then(Value::as_f64)
        .filter(|w| w.is_finite() && *w > 0.0)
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

fn row(entity: &Entity, source_index: usize) -> Row {
    let field_text = |key: &str| {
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
    let text = match entity.kind {
        Kind::TextBox => field_text("text"),
        _ => field_text("contents"),
    };
    let created_at_ms = created_timestamp_ms(entity).unwrap_or(0);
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
        author: entity.author.clone().unwrap_or_default().trim().to_owned(),
        created_at_ms,
        display_ms: display_timestamp_ms(entity),
        source_index,
        replies,
        deletable: entity.fields.get("readOnly") != Some(&Value::Bool(true)),
    }
}

/// Orders live annotations by page, creation time, then source order
/// (`compareAnnotationCommentSummaries` in `app/utils/pdfAnnotationComments.ts`).
fn compare_rows(a: &Row, b: &Row) -> std::cmp::Ordering {
    (a.page, a.created_at_ms, a.source_index, a.id.as_str()).cmp(&(
        b.page,
        b.created_at_ms,
        b.source_index,
        b.id.as_str(),
    ))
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

impl Viewer {
    /// Count of live annotations for the sidebar header summary.
    pub(super) fn live_annotation_count(&self) -> Option<usize> {
        let edits = self.document.as_ref()?.edits.as_ref()?;
        edits.ready().then(|| edits.live().count())
    }

    /// The rows in view: live annotations ordered by page, creation time, then
    /// source order, filtered by the query.
    fn note_rows(&mut self, query: &str, cx: &gpui::App) -> Option<(Rc<Vec<Row>>, ListState)> {
        let document = self.shared()?.entity_id();
        let edits = self.document.as_ref()?.edits.as_ref()?;
        if !edits.ready() {
            return None;
        }
        let generation = edits.generation();
        let strings = &cx.global::<Settings>().active.strings;
        let language = strings.language;
        let sidebar = self.tab.sidebar.as_mut()?;
        let previous = sidebar
            .notes
            .as_ref()
            .filter(|list| list.document == document && list.query == query);
        if let Some(list) = previous
            && list.generation == generation
            && list.language == language
        {
            return Some((list.rows.clone(), list.state.clone()));
        }
        let mut rows: Vec<Row> = edits
            .live()
            .enumerate()
            .map(|(source_index, entity)| row(entity, source_index))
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
        let rows = Rc::new(rows);
        sidebar.notes = Some(NoteList {
            document,
            generation,
            query: query.to_owned(),
            language,
            rows: rows.clone(),
            state: state.clone(),
        });
        self.clear_note_bounds();
        Some((rows, state))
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
        let dark = active.dark;
        let theme = Theme::new(dark);
        let palette = if dark { tokens::DARK } else { tokens::LIGHT };
        let highlight_bg = palette.search_highlight_bg;
        let strings = active.strings.clone();
        let Some(sidebar) = self.tab.sidebar.as_mut() else {
            return div().into_any_element();
        };
        let field = sidebar
            .notes_query
            .get_or_insert_with(|| cx.new(|cx| Field::sidebar("", cx)))
            .clone();
        let query = field.read(cx).text().to_owned();
        let normalized_query = query.trim().to_lowercase();
        let rows = self.note_rows(&normalized_query, cx);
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
                        div().font_weight(FontWeight::SEMIBOLD).child(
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
        let Some((rows, state)) = rows else {
            self.clear_note_bounds();
            let show_loading = self.notes_loading.active(true, cx);
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .child(header)
                .when(show_loading, |panel| {
                    panel.child(
                        div()
                            .text_sm()
                            .text_color(theme.muted)
                            .child(strings.text("common.loading").to_owned()),
                    )
                })
                .into_any_element();
        };
        self.notes_loading.active(false, cx);
        if rows.is_empty() {
            self.clear_note_bounds();
            let (title, hint) = if normalized_query.is_empty() {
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
        let selection = self.editor.selected().map(str::to_owned);
        let entity = cx.entity();
        let page_word = strings.text("annotations.page").to_owned();
        let delete_label = strings.text("annotations.delete").to_owned();
        let query_for_rows = normalized_query;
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
                div().flex().items_center().gap_1().children(chip).child(
                    div().flex_1().min_w_0().text_sm().child(highlighted_text(
                        heading.clone(),
                        &query_for_rows,
                        highlight_bg,
                    )),
                ),
            );
            if let Some(style) = &row.shape_style {
                let stroke_rgb = style.stroke_color.or(style.fill_color);
                let stroke_h = style
                    .stroke_width_tenths
                    .map_or(2.0, |t| (t as f32 / 10.0).clamp(1.0, 6.0));
                let opacity = f32::from(style.opacity_hundredths) / 100.0;
                let style_label = style.label(&strings);
                let stroke_bar = div()
                    .flex_none()
                    .w(px(24.))
                    .h(px(stroke_h))
                    .rounded_full()
                    .opacity(opacity)
                    .bg(stroke_rgb.map_or(theme.text, |[r, g, b]| {
                        gpui::rgb(u32::from_be_bytes([0, r, g, b])).into()
                    }));
                let fill_swatch = style.fill_color.map(|[r, g, b]| {
                    div()
                        .flex_none()
                        .size(px(10.))
                        .rounded_sm()
                        .border_1()
                        .border_color(theme.border)
                        .opacity(opacity)
                        .bg(gpui::rgb(u32::from_be_bytes([0, r, g, b])))
                });
                body = body.child(
                    div()
                        .id(("note-shape-style", ix))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(stroke_bar)
                        .children(fill_swatch)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(theme.muted)
                                .truncate()
                                .child(highlighted_text(
                                    style_label,
                                    &query_for_rows,
                                    highlight_bg,
                                )),
                        ),
                );
            } else if !row.text.is_empty() {
                body = body.child(div().text_sm().line_clamp(3).child(highlighted_text(
                    row.text.clone(),
                    &query_for_rows,
                    highlight_bg,
                )));
            }
            let time_label = time_label(row.display_ms, &strings).unwrap_or_default();
            if !row.author.is_empty() || !time_label.is_empty() {
                let mut meta = div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .text_color(theme.muted)
                    .min_w_0();
                if !row.author.is_empty() {
                    meta = meta.child(div().truncate().child(highlighted_text(
                        row.author.clone(),
                        &query_for_rows,
                        highlight_bg,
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
                            d.child(div().text_xs().text_color(theme.muted).truncate().child(
                                highlighted_text(author.clone(), &query_for_rows, highlight_bg),
                            ))
                        })
                        .child(div().line_clamp(3).child(highlighted_text(
                            text.clone(),
                            &query_for_rows,
                            highlight_bg,
                        ))),
                );
            }
            let delete = row.deletable.then(|| {
                crate::ui::IconButton::new(
                    ("note-delete", ix),
                    "ph:trash",
                    format!("{delete_label} · {heading}"),
                )
                .size(px(24.))
                .icon_size(px(14.))
                .icon_color(theme.muted)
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
                        .aria_label(row.accessible_name(&heading, &time_label))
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

    /// The sidebar's 4-icon tab strip (`AppSidebarShell.vue` parity):
    /// Pages, Annotations, Bookmarks, and Search (C6, Handoff 12).
    pub(super) fn sidebar_tabs(
        &self,
        panel: Panel,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let strings = active.strings.clone();
        let tab = |id: &'static str, which: Panel, key: &'static str, icon: &'static str| {
            let on = panel == which;
            let label = strings.text(key).to_owned();
            div()
                .id(id)
                .role(Role::Tab)
                .keyboard_control(theme)
                .aria_label(label.clone())
                .aria_selected(on)
                .relative()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .justify_center()
                .gap_1()
                .h(px(30.))
                .px_1p5()
                .rounded_md()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if on { theme.primary } else { theme.muted })
                .when(!on, |d| {
                    d.hover(move |s| s.bg(theme.hover).text_color(theme.text))
                })
                .cursor_pointer()
                .child(gpui::svg().path(icon).size(px(15.)).text_color(if on {
                    theme.primary
                } else {
                    theme.muted
                }))
                .when(compact, |d| {
                    d.tooltip_show_delay(crate::ui::TOOLTIP_DELAY)
                        .tooltip(crate::ui::tooltip(label.clone(), ""))
                })
                .when(!compact, |d| d.child(div().truncate().child(label)))
                .when(on, |d| {
                    d.child(
                        div()
                            .absolute()
                            .bottom(px(-4.))
                            .left(px(4.))
                            .right(px(4.))
                            .h(px(2.))
                            .bg(theme.primary),
                    )
                })
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.show_sidebar_panel(which, window, cx)
                }))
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
        cx: &gpui::App,
    ) -> AnyElement {
        let title_key = match panel {
            Panel::Pages => "sidebar.pages",
            Panel::Annotations => "sidebar.annotations",
            Panel::Bookmarks => "sidebar.bookmarks",
            Panel::Search => "sidebar.search",
        };
        div()
            .id("sidebar-header")
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2p5()
            .pt_2()
            .pb_1()
            .child(
                div()
                    .font_family(crate::ui::display_font(cx))
                    .text_lg()
                    .text_color(theme.strong)
                    .truncate()
                    .child(strings.text(title_key).to_owned()),
            )
            .when_some(summary.filter(|s| !s.is_empty()), |d, summary| {
                d.child(
                    div()
                        .id("sidebar-header-summary")
                        .flex_none()
                        .text_xs()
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
                let label = cx
                    .global::<Settings>()
                    .active
                    .strings
                    .text("sidebar.search")
                    .to_owned();
                Some(
                    sidebar
                        .query
                        .get_or_insert_with(|| cx.new(|cx| Field::inline_search(&text, label, cx)))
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
            fields: fields.as_object().unwrap().clone(),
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
    fn annotation_time_ignores_the_legacy_epoch_without_rewriting_the_note() {
        for modified in [json!(0), json!("D:19700101000000Z")] {
            let mut note = entity("legacy", 0, Kind::Note, json!({"modifiedAt": modified}));
            assert_eq!(display_timestamp_ms(&note), None);
            note.fields
                .insert("createdAt".into(), json!(1781526840000_i64));
            assert_eq!(display_timestamp_ms(&note), Some(1781526840000));
            assert_eq!(note.fields["modifiedAt"], modified);
        }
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
        let expected = time_label(row(&note, 0).display_ms, &Strings::default()).unwrap();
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
                let (first, _) = viewer.note_rows("", cx).unwrap();
                assert_eq!(first.len(), 1);
                viewer.focus_note("a", window, cx);
                let (selected, _) = viewer.note_rows("", cx).unwrap();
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

    #[test]
    fn a_row_reads_its_kind_text_and_replies_and_the_filter_matches_them() {
        let strings = Strings::default();
        let highlight = entity(
            "a",
            2,
            Kind::TextMarkup,
            json!({"subtype": "Highlight", "contents": "Check this", "color": "#ffd400",
                "createdAt": "2026-04-12T09:30:00Z",
                "replies": [{"author": "Editor", "contents": "Done", "state": "Accepted"},
                    {"author": "Nobody", "contents": "  "}]}),
        );
        let found = row(&highlight, 0);
        assert_eq!(found.kind, "annotations.highlightLabel");
        assert_eq!(found.page, 3);
        assert_eq!(found.color, Some([0xff, 0xd4, 0x00]));
        assert_eq!(found.display_ms, Some(1775986200000));
        let label = time_label(found.display_ms, &strings).unwrap();
        assert_eq!(found.replies, vec![("Editor".into(), "Done".into())]);
        assert_eq!(
            found.accessible_name("Highlight · Page 3", &label),
            format!("Highlight · Page 3 · Check this · Reviewer · {label} · Editor · Done")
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
            row(&restored, 0).replies.is_empty(),
            "no object, no replies"
        );
        let ink = entity(
            "b",
            2,
            Kind::Shape,
            json!({"tool": "draw", "strokeColor": "#e11d48", "strokeWidth": 2.5, "fillColor": "#fde047", "readOnly": true}),
        );
        let found = row(&ink, 1);
        assert_eq!(found.kind, "annotations.freehandLineLabel");
        assert!(!found.deletable && !found.selected(None));
        let style = found.shape_style.as_ref().expect("shape style preview");
        assert_eq!(style.stroke_width_tenths, Some(25));
        assert_eq!(style.fill_color, Some([0xfd, 0xe0, 0x47]));
        assert!(style.label(&strings).contains("2.5 pt"));
    }

    #[test]
    fn ed38_comments_order_by_page_creation_time_then_source_order() {
        let p2_early = row(
            &entity(
                "p2-early",
                1,
                Kind::Note,
                json!({"contents": "p2", "createdAt": "2026-01-01T08:00:00Z"}),
            ),
            0,
        );
        let p1_late = row(
            &entity(
                "p1-late",
                0,
                Kind::Note,
                json!({"contents": "late", "createdAt": "2026-01-02T12:00:00Z"}),
            ),
            1,
        );
        let p1_early_second = row(
            &entity(
                "p1-early-2",
                0,
                Kind::Note,
                json!({"contents": "early2", "creationDate": "D:20260101090000Z"}),
            ),
            3,
        );
        let p1_early_first = row(
            &entity(
                "p1-early-1",
                0,
                Kind::Note,
                json!({"contents": "early1", "createdAt": "2026-01-01T09:00:00Z"}),
            ),
            2,
        );
        let p1_undated = row(
            &entity("p1-undated", 0, Kind::Note, json!({"contents": "none"})),
            4,
        );
        let p1_m_only = row(
            &entity(
                "p1-m-only",
                0,
                Kind::Note,
                json!({"contents": "pdf-m", "M": "D:20260101120000Z"}),
            ),
            5,
        );
        let mut rows = [
            p2_early,
            p1_late,
            p1_m_only,
            p1_early_second,
            p1_early_first,
            p1_undated,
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
            "orders by page, then creation time (unknown = 0), then source order"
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
}
