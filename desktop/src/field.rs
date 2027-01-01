//! A multiline text field on GPUI's input handler (section 8.2). Layout and
//! caret geometry come from `text_layout`; GPUI shapes each directional run.
mod accessibility;
use crate::shell::{settings::Settings, theme::Theme};
use crate::text_layout::{self, Affinity, BaseDirection, Layout, Shaped};
use crate::ui::tokens;
use gpui::{
    Animation, AnimationExt as _, App, Bounds, ClipboardItem, Context, CursorStyle, Element,
    ElementId, ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable,
    GlobalElementId, Hsla, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Role, ShapedLine, SharedString, Style, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window, WindowTextSystem, actions, div, fill, font, point,
    prelude::*, px, rgba, size,
};
use std::{borrow::Cow, collections::HashSet, ops::Range, rc::Rc, time::Duration};
use unicode_segmentation::UnicodeSegmentation;

actions!(
    field,
    [
        CommitNote,
        CancelNote,
        CommitPage,
        CancelPage,
        CommitZoom,
        CancelZoom,
        CommitSearch,
        PreviousSearch,
        NextMatch,
        PreviousMatch,
        CancelSearch,
        CommitPassword,
        CancelPassword,
        Backspace,
        Delete,
        Left,
        Right,
        Up,
        Down,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        Home,
        End,
        SelectHome,
        SelectEnd,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        DeleteWordBefore,
        DeleteWordAfter,
        SelectAll,
        Newline,
        Copy,
        Cut,
        Paste,
        Undo,
        Redo,
    ]
);

const CONTEXT: &str = "TextField";
pub(crate) const FONT_SIZE: f32 = 20.0;
pub(crate) const LINE_HEIGHT: f32 = 30.0;
const VISIBLE_LINES: usize = 5;
/// Forward, a step by words ends at the end of a word on macOS and at the start of the next one elsewhere.
const WORD_STEP_ENDS_AT_END: bool = cfg!(target_os = "macos");

fn freetext_fonts() -> Vec<Cow<'static, [u8]>> {
    vec![
        Cow::Borrowed(include_bytes!(
            "../../public/fonts/annotation/DejaVuSans.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../public/fonts/annotation/NotoSansHebrew-Regular.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../public/fonts/annotation/NotoSansSyriac-Regular.ttf"
        )),
    ]
}

/// Install once at application startup for either the reader or the toolkit probe.
pub fn install(cx: &mut App) {
    if let Err(error) = cx.text_system().add_fonts(freetext_fonts()) {
        log::warn!(target: "probe", "cannot load the FreeText fonts: {error:#}");
    }
    let context = Some(CONTEXT);
    // The key that makes an arrow or a deletion go by words.
    macro_rules! by_word {
        ($key:literal) => {
            if cfg!(target_os = "macos") {
                concat!("alt-", $key)
            } else {
                concat!("ctrl-", $key)
            }
        };
    }
    // GPUI resolves "secondary" only for keymaps parsed with an OS.
    macro_rules! secondary {
        ($key:literal) => {
            if cfg!(target_os = "macos") {
                concat!("cmd-", $key)
            } else {
                concat!("ctrl-", $key)
            }
        };
    }
    cx.bind_keys([
        KeyBinding::new(secondary!("enter"), CommitNote, Some("Note")),
        KeyBinding::new("escape", CancelNote, Some("Note")),
        KeyBinding::new("backspace", Backspace, context),
        KeyBinding::new("delete", Delete, context),
        KeyBinding::new("left", Left, context),
        KeyBinding::new("right", Right, context),
        KeyBinding::new("up", Up, context),
        KeyBinding::new("down", Down, context),
        KeyBinding::new("shift-left", SelectLeft, context),
        KeyBinding::new("shift-right", SelectRight, context),
        KeyBinding::new("shift-up", SelectUp, context),
        KeyBinding::new("shift-down", SelectDown, context),
        KeyBinding::new("home", Home, context),
        KeyBinding::new("end", End, context),
        KeyBinding::new("shift-home", SelectHome, context),
        KeyBinding::new("shift-end", SelectEnd, context),
        KeyBinding::new(by_word!("left"), WordLeft, context),
        KeyBinding::new(by_word!("right"), WordRight, context),
        KeyBinding::new(by_word!("shift-left"), SelectWordLeft, context),
        KeyBinding::new(by_word!("shift-right"), SelectWordRight, context),
        KeyBinding::new(by_word!("backspace"), DeleteWordBefore, context),
        KeyBinding::new(by_word!("delete"), DeleteWordAfter, context),
        KeyBinding::new("enter", Newline, context),
        KeyBinding::new("enter", CommitPage, Some("PageNumber")),
        KeyBinding::new("escape", CancelPage, Some("PageNumber")),
        KeyBinding::new("enter", CommitZoom, Some("ZoomLevel")),
        KeyBinding::new("escape", CancelZoom, Some("ZoomLevel")),
        KeyBinding::new("enter", CommitSearch, Some("SearchQuery")),
        KeyBinding::new("shift-enter", PreviousSearch, Some("SearchQuery")),
        KeyBinding::new("escape", CancelSearch, Some("SearchQuery")),
        KeyBinding::new("enter", CommitPassword, Some("PasswordField")),
        KeyBinding::new("escape", CancelPassword, Some("PasswordField")),
        KeyBinding::new(secondary!("a"), SelectAll, context),
        KeyBinding::new(secondary!("c"), Copy, context),
        KeyBinding::new(secondary!("x"), Cut, context),
        KeyBinding::new(secondary!("v"), Paste, context),
        KeyBinding::new(secondary!("z"), Undo, context),
        KeyBinding::new(secondary!("shift-z"), Redo, context),
    ]);
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        // GPUI routes Control chords straight to the keymap, bypassing
        // AppKit's moveToBeginningOfLine: and moveToEndOfLine: commands.
        KeyBinding::new("ctrl-a", Home, context),
        KeyBinding::new("ctrl-e", End, context),
        KeyBinding::new("cmd-left", Home, context),
        KeyBinding::new("cmd-right", End, context),
        KeyBinding::new("cmd-shift-left", SelectHome, context),
        KeyBinding::new("cmd-shift-right", SelectEnd, context),
    ]);
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([KeyBinding::new("ctrl-y", Redo, context)]);
}

/// The FreeText faces of `native/pdf-page-ops` `text_box_font.rs`: script
/// faces claim their own ranges, DejaVu Sans (or an explicit UI override such
/// as monospace for inline numeric inputs) the rest, and the platform falls
/// back for anything none of them covers.
fn family_for(character: char, fallback: Option<&'static str>) -> &'static str {
    match character {
        '\u{0590}'..='\u{05ff}' | '\u{fb1d}'..='\u{fb4f}' => "Noto Sans Hebrew",
        '\u{0700}'..='\u{074f}' | '\u{0860}'..='\u{086f}' => "Noto Sans Syriac",
        _ => fallback.unwrap_or("DejaVu Sans"),
    }
}

struct Snapshot {
    text: String,
    anchor: usize,
    head: usize,
    affinity: Affinity,
}

/// A preedit is provisional. It owns the original text and selection until
/// the input method either accepts the replacement or cancels it.
struct Composition {
    before: Snapshot,
    marked: Range<usize>,
}

#[derive(Default)]
struct ActiveCompositions(Vec<gpui::WeakEntity<Field>>);

impl gpui::Global for ActiveCompositions {}

/// Whether any composing [`Field`] still holds its window's logical focus.
pub(crate) fn any_composing(cx: &mut App) -> bool {
    let fields: Vec<_> = cx
        .try_global::<ActiveCompositions>()
        .map(|active| {
            active
                .0
                .iter()
                .filter_map(gpui::WeakEntity::upgrade)
                .filter(|field| {
                    let field = field.read(cx);
                    field.composition.is_some() && !field.disabled
                })
                .collect()
        })
        .unwrap_or_default();
    !fields.is_empty()
        && cx.windows().into_iter().any(|window| {
            window
                .update(cx, |_, window, cx| {
                    fields
                        .iter()
                        .any(|field| field.read(cx).focus_handle.is_focused(window))
                })
                .unwrap_or(false)
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Probe,
    Page,
    /// Inline custom zoom percentage inside the zoom popover (`PdfZoomDropdown`).
    Zoom,
    /// A single-line query: the sidebar's search (M14).
    Search,
    /// A single-line masked password input (`DocumentPasswordDialog.vue`).
    /// Never exposes plaintext to accessibility, logs, recovery, or the clipboard,
    /// and zeroizes its buffers on clear or drop.
    Password,
    Prefix,
    Draft,
    Pending,
    Composer,
    /// A paragraph of the text review (A25): multiline, with no note actions.
    Paragraph,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum DragMode {
    #[default]
    None,
    Char,
    Word(Range<usize>),
    Line(Range<usize>),
}

/// Edit-menu availability of the currently focused [`Field`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EditState {
    pub can_cut: bool,
    pub can_copy: bool,
    pub can_paste: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    /// The field passes on what it cannot undo itself to the page.
    pub page_history: bool,
}

#[derive(Default)]
struct ActiveField(Option<gpui::WeakEntity<Field>>);

impl gpui::Global for ActiveField {}

/// Returns the Edit-menu state of the focused [`Field`], or `None` if focus is
/// not inside a text field.
pub fn focused_edit_state(window: &Window, cx: &App) -> Option<EditState> {
    let entity = cx.try_global::<ActiveField>()?.0.as_ref()?.upgrade()?;
    let field = entity.read(cx);
    if field.disabled || !field.focus_handle.is_focused(window) {
        return None;
    }
    let writable = !field.is_locked();
    let has_selection = field.mode != Mode::Password && !field.selection().is_empty();
    Some(EditState {
        can_cut: writable && has_selection,
        can_copy: has_selection,
        can_paste: writable,
        can_undo: writable && (field.is_composing() || !field.undo.is_empty()),
        can_redo: writable && (field.is_composing() || !field.redo.is_empty()),
        page_history: writable && field.passes_history(),
    })
}

/// A multiline editor. The parent handles CommitNote and CancelNote actions
/// and owns the PDF transaction. Only the synthetic probe logs field text.
pub struct Field {
    mode: Mode,
    focus_handle: FocusHandle,
    text: String,
    anchor: usize,
    head: usize,
    affinity: Affinity,
    goal_x: Option<f32>,
    composition: Option<Composition>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    typing: bool,
    pub(crate) local_history: bool,
    pub(crate) width: f32,
    pub(crate) direction: BaseDirection,
    layout: Option<Rc<Layout<Piece>>>,
    /// The text the layout was made from.
    laid_out: String,
    bounds: Option<Bounds<Pixels>>,
    first_line: usize,
    drag: DragMode,
    logged: Option<String>,
    logged_layout: Option<String>,
    /// The accessible name of an annotation or a review paragraph.
    label: Option<String>,
    /// The text colour of the last render, from the active theme.
    ink: Hsla,
    /// When true, `Field::render` omits its own outer border/background/width
    /// so a `ui/` wrapper (such as `ui::SearchField` or `ui::text_field`)
    /// owns the frame, leading icon, placeholder and trailing controls.
    bare: bool,
    font_size: f32,
    line_height: f32,
    visible_lines: usize,
    min_visible_lines: usize,
    max_visible_lines: Option<usize>,
    align: TextAlign,
    font_family: Option<&'static str>,
    font_features: gpui::FontFeatures,
    disabled: bool,
    read_only: bool,
    password_too_long: bool,
    /// A PDF password, whose format limits its length; other masked text has no limit.
    pdf_password: bool,
    /// The most UTF-8 bytes the reader can make the text; what does not fit is left out.
    max_bytes: Option<usize>,
}

impl Drop for Field {
    fn drop(&mut self) {
        if self.mode == Mode::Password {
            self.wipe_secret();
        }
    }
}

impl Field {
    /// An inline toolbar page field (`PdfPageDropdown.vue`) holding `text`
    /// (the current page's printed label or ordinal), aligned in the toolbar's
    /// tabular UI face with all text selected on open.
    pub fn inline_page(
        text: String,
        label: String,
        align: TextAlign,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field = Self::new(cx.focus_handle().tab_stop(true), Mode::Page, 10_000.0);
        field.label = Some(label);
        field.text = text;
        field.anchor = 0;
        field.head = field.text.len();
        field.bare = true;
        field.font_size = tokens::TEXT_SIZE_BODY * scale;
        field.line_height = 20.0 * scale;
        field.align = align;
        field.font_family = Some(crate::ui::FONT);
        field.font_features = crate::ui::tabular_digits();
        field
    }

    /// An inline custom zoom percentage field inside the zoom popover
    /// (`PdfZoomDropdown.vue`), centered in the tabular UI face with all text selected on open.
    pub fn inline_zoom(text: String, label: String, scale: f32, cx: &mut Context<Self>) -> Self {
        let mut field = Self::new(cx.focus_handle().tab_stop(true), Mode::Zoom, 10_000.0);
        field.label = Some(label);
        field.text = text;
        field.anchor = 0;
        field.head = field.text.len();
        field.bare = true;
        field.font_size = tokens::TEXT_SIZE_BODY_SM * scale;
        field.line_height = 20.0 * scale;
        field.align = TextAlign::Center;
        field.font_family = Some(crate::ui::FONT);
        field.font_features = crate::ui::tabular_digits();
        field
    }

    /// Compare linked edits against the committed paragraph, ignoring live preedit text.
    pub(crate) fn paragraph_text(&self) -> &str {
        self.composition
            .as_ref()
            .map_or(&self.text, |c| &c.before.text)
    }

    /// A newer draft of this field must leave the previous text reachable by Undo.
    pub(crate) fn restore_draft_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.entry().is_some_and(|old| old != text) {
            self.undo.push(self.snapshot());
            self.redo.clear();
            self.sync_text(text, false, None, cx);
        }
    }

    /// Replaces the field's text without pushing an undo step.
    pub(crate) fn sync_text(
        &mut self,
        text: &str,
        select_all: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        // A linked paragraph now has a different base. Its shared draft owns Undo.
        if self.mode == Mode::Paragraph {
            self.undo.clear();
            self.redo.clear();
        }
        self.drag = DragMode::None;
        self.text = text.to_owned();
        self.composition = None;
        self.anchor = if select_all { 0 } else { self.text.len() };
        self.head = self.text.len();
        self.affinity = Affinity::Downstream;
        self.goal_x = None;
        self.typing = false;
        if let Some(window) = window {
            window.notify_text_input_changed(&self.focus_handle);
            window.invalidate_character_coordinates();
        }
        cx.notify();
    }

    /// Selects the entire field text (used on focus of inline numeric fields).
    pub(crate) fn select_all_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.anchor = 0;
        self.set_caret(self.text.len(), Affinity::Downstream, true, window, cx);
    }

    /// The committed text, none while a composition is open.
    pub fn entry(&self) -> Option<&str> {
        if self.composition.is_some() {
            return None;
        }
        Some(&self.text)
    }

    /// The text without the half-entered part of an input method: what a list filters by.
    pub fn settled(&self) -> &str {
        match &self.composition {
            Some(composition) => &composition.before.text,
            None => &self.text,
        }
    }

    pub fn composer(width: f32, cx: &mut Context<Self>) -> Self {
        let mut field = Self::new(cx.focus_handle().tab_stop(true), Mode::Composer, width);
        field.bare = true;
        field.set_composer_layout(width, cx);
        field.visible_lines = 1;
        field.min_visible_lines = 1;
        field.max_visible_lines = Some(8);
        field.font_family = Some(crate::ui::FONT);
        field
    }

    /// The draft may already have text after an edit, a crash or a tab move.
    pub fn note(text: &str, label: String, cx: &mut Context<Self>) -> Self {
        let mut field = Self::new(cx.focus_handle().tab_stop(true), Mode::Draft, 360.0);
        field.label = Some(label);
        field.text = text.to_owned();
        field.head = field.text.len();
        field.anchor = field.head;
        field
    }

    pub(crate) fn set_composer_layout(&mut self, width: f32, cx: &App) {
        let size = f32::from(crate::ui::font_px(cx, tokens::TEXT_SIZE_BODY));
        self.set_paragraph_layout(width, size, (size * tokens::LINE_HEIGHT_BODY).round());
    }

    pub(crate) fn set_paragraph_layout(&mut self, width: f32, font_size: f32, line_height: f32) {
        let width = width.max(1.);
        if (self.width - width).abs() > f32::EPSILON
            || (self.font_size - font_size).abs() > f32::EPSILON
            || (self.line_height - line_height).abs() > f32::EPSILON
        {
            self.width = width;
            self.font_size = font_size;
            self.line_height = line_height;
            self.layout = None;
            self.laid_out.clear();
            self.goal_x = None;
        }
    }

    pub(crate) fn set_paragraph_direction(
        &mut self,
        direction: BaseDirection,
        cx: &mut Context<Self>,
    ) {
        if self.direction != direction {
            self.direction = direction;
            self.layout = None;
            self.laid_out.clear();
            self.goal_x = None;
            cx.notify();
        }
    }

    pub(crate) fn paragraph_line_height(&self) -> f32 {
        self.line_height
    }

    #[cfg(test)]
    pub(crate) fn layout_width(&self) -> f32 {
        self.width
    }

    #[cfg(test)]
    pub(crate) fn paragraph_metrics(&self) -> (bool, usize, f32, f32) {
        (self.bare, self.head, self.font_size, self.line_height)
    }

    /// A FreeText field occupies the content area inside the PDF label.
    pub(crate) fn set_label_layout(&mut self, content: gpui::Size<Pixels>, em: f32, ink: Hsla) {
        self.bare = true;
        self.width = f32::from(content.width).max(1.);
        self.font_size = em;
        self.line_height = 1.35 * em;
        self.visible_lines = (f32::from(content.height) / self.line_height)
            .round()
            .max(1.) as usize;
        self.ink = ink;
    }

    fn inline_label(&self) -> bool {
        self.bare && matches!(self.mode, Mode::Draft | Mode::Pending)
    }

    pub fn search(text: &str, cx: &mut Context<Self>) -> Self {
        let mut field = Self::new(cx.focus_handle().tab_stop(true), Mode::Search, 180.0);
        field.text = text.to_owned();
        field.head = field.text.len();
        field.anchor = field.head;
        field
    }

    /// A single-line masked password input styled for `ui::text_field`.
    /// Masks every grapheme as a bullet (`•`), disables copy/cut, omits
    /// accessibility values and text runs, and zeroizes all buffers on clear or drop.
    pub fn password(label: String, cx: &mut Context<Self>) -> Self {
        let mut field = Self::new(cx.focus_handle().tab_stop(true), Mode::Password, 10_000.0)
            .with_inline_style();
        field.label = Some(label);
        field.direction = BaseDirection::Ltr;
        field.pdf_password = true;
        field
    }

    /// Number of characters currently held in a password field (never its text).
    pub(crate) fn secret_chars(&self) -> usize {
        self.text.chars().count()
    }

    pub(crate) fn password_too_long(&self) -> bool {
        self.password_too_long
    }

    fn wipe_secret(&mut self) {
        crate::pilot_edit::wipe_string(&mut self.text);
        crate::pilot_edit::wipe_string(&mut self.laid_out);
        for snap in &mut self.undo {
            crate::pilot_edit::wipe_string(&mut snap.text);
        }
        self.undo.clear();
        for snap in &mut self.redo {
            crate::pilot_edit::wipe_string(&mut snap.text);
        }
        self.redo.clear();
        if let Some(mut composition) = self.composition.take() {
            crate::pilot_edit::wipe_string(&mut composition.before.text);
        }
    }

    /// Zeroizes the password field and all its undo/composition buffers.
    pub(crate) fn clear_secret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wipe_secret();
        self.password_too_long = false;
        self.anchor = 0;
        self.head = 0;
        self.affinity = Affinity::Downstream;
        self.goal_x = None;
        self.typing = false;
        self.layout = None;
        self.drag = DragMode::None;
        window.notify_text_input_changed(&self.focus_handle);
        window.invalidate_character_coordinates();
        cx.notify();
    }

    /// Moves the password out into a zeroizing `Secret`, wiping all buffers left in this field.
    pub(crate) fn take_secret(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> crate::pilot_edit::Secret {
        let owned = std::mem::take(&mut self.text);
        let secret = crate::pilot_edit::Secret::from_owned(owned);
        self.clear_secret(window, cx);
        secret
    }

    /// Pastes from the system clipboard into this field, respecting mode rules.
    pub(crate) fn paste_from_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.paste(&Paste, window, cx);
    }

    /// A labelled single-line field, with the same selection and clipboard behavior as search.
    pub fn range(label: String, cx: &mut Context<Self>) -> Self {
        let mut field = Self::search("", cx);
        field.label = Some(label);
        field.width = 220.;
        field
    }

    pub fn prefix(label: String, cx: &mut Context<Self>) -> Self {
        let mut field = Self::range(label, cx);
        field.mode = Mode::Prefix;
        field
    }

    /// A compact single-line `#rrggbb` field for [`crate::ui::ColorPicker`], in the text size of
    /// the picker's label and buttons beside it.
    pub(crate) fn hex(initial: &str, label: String, cx: &mut Context<Self>) -> Self {
        let mut field = Self::search(initial, cx);
        field.label = Some(label);
        field.width = f32::from(crate::ui::font_px(cx, 112.));
        field.font_size = f32::from(crate::ui::font_px(cx, tokens::FONT_SIZE_SM));
        field.line_height = f32::from(crate::ui::font_px(cx, tokens::CONTROL_LINE_HEIGHT_SM));
        field
    }

    /// A search field that fits the sidebar: its 200 logical pixels less the padding and the field's frame.
    pub fn sidebar(text: &str, cx: &mut Context<Self>) -> Self {
        let mut field = Self::search(text, cx);
        field.width = 172.0;
        field
    }

    /// A paragraph of the text review, named `label` for assistive technology.
    /// Frameless (`bare`), auto-sized to its full wrapped line count, starting
    /// at the top of the paragraph with body typography (`WorkspaceTextReview.vue`).
    pub fn paragraph(text: &str, label: String, width: f32, cx: &mut Context<Self>) -> Self {
        let mut field = Self::new(cx.focus_handle().tab_stop(true), Mode::Paragraph, width);
        field.text = text.to_owned();
        field.head = 0;
        field.anchor = 0;
        field.first_line = 0;
        field.bare = true;
        field.font_size = tokens::TEXT_SIZE_CONTROL;
        field.line_height = (tokens::TEXT_SIZE_CONTROL * 1.7).round();
        field.label = Some(label);
        field
    }

    pub(crate) fn probe(cx: &mut Context<Self>) -> Self {
        Self::new(cx.focus_handle().tab_stop(true), Mode::Probe, 200.0)
    }

    /// A single-line search or input field styled for `ui::SearchField` /
    /// `ui::text_field` (14 px text, 20 px line height, frameless so the
    /// wrapper owns the border, leading icon, placeholder and clear button).
    pub fn inline_search(text: &str, label: String, cx: &mut Context<Self>) -> Self {
        let mut field = Self::search(text, cx).with_inline_style();
        field.label = Some(label);
        field
    }

    /// Keeps the text within `max` UTF-8 bytes. A longer text it starts with stays, but cannot grow.
    pub(crate) fn with_max_bytes(mut self, max: usize) -> Self {
        self.max_bytes = Some(max);
        self
    }

    /// A frameless single-line numeric input for `ui::NumberField`, using the
    /// monospace face so stepping digits never shifts surrounding layout.
    pub(crate) fn inline_number(
        text: &str,
        label: String,
        centered: bool,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field = Self::search(text, cx).with_inline_style();
        field.label = Some(label);
        (field.font_size, field.line_height, field.align) =
            Self::number_metrics(centered, false, scale);
        field.font_family = Some(tokens::FONT_MONO[0]);
        field
    }

    fn number_metrics(centered: bool, compact: bool, scale: f32) -> (f32, f32, TextAlign) {
        let (font, line) = if compact {
            (tokens::FONT_SIZE_XS, tokens::CONTROL_LINE_HEIGHT_XS)
        } else {
            (tokens::TEXT_SIZE_BODY_SM, tokens::CONTROL_LINE_HEIGHT_SM)
        };
        (
            font * scale,
            line * scale,
            if centered {
                TextAlign::Center
            } else {
                TextAlign::Left
            },
        )
    }

    /// Updates scale, density, and text alignment of an inline numeric field in place.
    pub(crate) fn set_inline_number_layout(
        &mut self,
        centered: bool,
        compact: bool,
        scale: f32,
        cx: &mut Context<Self>,
    ) {
        let (font_size, line_height, align) = Self::number_metrics(centered, compact, scale);
        if (self.font_size - font_size).abs() > 1e-3
            || (self.line_height - line_height).abs() > 1e-3
            || self.align != align
        {
            self.font_size = font_size;
            self.line_height = line_height;
            self.align = align;
            self.layout = None;
            cx.notify();
        }
    }

    pub(crate) fn needs_inline_number_layout(
        &self,
        centered: bool,
        compact: bool,
        scale: f32,
    ) -> bool {
        let (font_size, line_height, align) = Self::number_metrics(centered, compact, scale);
        (self.font_size - font_size).abs() > 1e-3
            || (self.line_height - line_height).abs() > 1e-3
            || self.align != align
    }

    /// Updates scale and density of an inline text/search field (`FieldFrame`) in place.
    pub(crate) fn set_inline_text_layout(
        &mut self,
        font_size: f32,
        line_height: f32,
        cx: &mut Context<Self>,
    ) {
        if self.needs_inline_text_layout(font_size, line_height) {
            self.font_size = font_size;
            self.line_height = line_height;
            self.layout = None;
            cx.notify();
        }
    }

    pub(crate) fn needs_inline_text_layout(&self, font_size: f32, line_height: f32) -> bool {
        (self.font_size - font_size).abs() > 1e-3 || (self.line_height - line_height).abs() > 1e-3
    }

    pub(crate) fn is_disabled(&self) -> bool {
        self.disabled
    }

    /// Whether the text cannot change now: by its owner's wish, or while it is being saved.
    fn is_locked(&self) -> bool {
        self.read_only || self.mode == Mode::Pending
    }

    /// Whether the user can change the text, by typing or through an assistive tool.
    fn takes_input(&self) -> bool {
        !self.disabled && !self.is_locked()
    }

    pub(crate) fn set_disabled(
        &mut self,
        disabled: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.disabled == disabled {
            return;
        }
        self.disabled = disabled;
        if disabled {
            self.drag = DragMode::None;
        }
        self.focus_handle = self.focus_handle.clone().tab_stop(!disabled);
        if disabled
            && let Some(window) = window
            && self.focus_handle.is_focused(window)
        {
            window.blur(cx);
        }
        cx.notify();
    }

    /// Switches an existing single-line field (such as `Field::range` or
    /// `Field::search`) to the frameless 14 px / 20 px inline style used by
    /// `ui::SearchField` and `ui::text_field`.
    pub fn with_inline_style(mut self) -> Self {
        self.bare = true;
        self.font_size = tokens::FONT_SIZE_SM;
        self.line_height = tokens::CONTROL_LINE_HEIGHT_SM;
        self.width = 10_000.0;
        self
    }

    pub(crate) fn set_accessible_label(&mut self, label: String) {
        self.label = Some(label);
    }

    /// The 12 px text of Stable's `size="xs"` inputs.
    pub fn compact(mut self) -> Self {
        self.font_size = tokens::FONT_SIZE_XS;
        self
    }

    /// Shapes the text in the monospace face, for paths, names and flags.
    pub(crate) fn monospace(mut self, cx: &App) -> Self {
        self.font_family = Some(crate::ui::mono_font(cx));
        self
    }

    /// Puts the caret at the start, so a long value left alone shows its head.
    pub(crate) fn rest(&mut self) {
        self.anchor = 0;
        self.head = 0;
        self.affinity = Affinity::Downstream;
    }

    /// Turns a single-line field into a password field with the same text, or
    /// back, as changing the `type` of Stable's input does.
    pub(crate) fn set_masked(&mut self, masked: bool, cx: &mut Context<Self>) {
        let (mode, direction) = if masked {
            (Mode::Password, BaseDirection::Ltr)
        } else {
            (Mode::Search, BaseDirection::Auto)
        };
        if self.mode != mode {
            self.mode = mode;
            self.direction = direction;
            self.layout = None;
            cx.notify();
        }
    }

    /// Whether an IME composition preedit is currently active.
    pub fn is_composing(&self) -> bool {
        self.composition.is_some()
    }

    pub(crate) fn is_bare(&self) -> bool {
        self.bare
    }

    /// Returns `(line_top, line_bottom, glyph_top, glyph_bottom)` for the first
    /// painted line using the host shaper's actual ascent/descent metrics and
    /// GPUI's `paint_line` centering formula.
    #[cfg(test)]
    pub(crate) fn painted_glyph_vertical_span(&self) -> Option<(Pixels, Pixels, Pixels, Pixels)> {
        let bounds = self.bounds?;
        let layout = self.layout.as_ref()?;
        let line = layout.lines.first()?;
        let mut max_ascent = px(0.0);
        let mut max_descent = px(0.0);
        for run in &line.runs {
            for part in &run.payload.parts {
                if part.line.ascent > max_ascent {
                    max_ascent = part.line.ascent;
                }
                if part.line.descent > max_descent {
                    max_descent = part.line.descent;
                }
            }
        }
        let line_h = px(self.line_height);
        let padding_top = (line_h - max_ascent - max_descent) / 2.0;
        let glyph_top = bounds.top() + padding_top;
        let glyph_bottom = glyph_top + max_ascent + max_descent;
        Some((bounds.top(), bounds.bottom(), glyph_top, glyph_bottom))
    }

    pub(crate) fn set_read_only(&mut self, read_only: bool, cx: &mut Context<Self>) {
        if self.read_only == read_only {
            return;
        }
        self.read_only = read_only;
        if read_only {
            if let Some(composition) = self.composition.take() {
                self.drag = DragMode::None;
                self.text = composition.before.text;
                self.anchor = composition.before.anchor;
                self.head = composition.before.head;
                self.affinity = composition.before.affinity;
                self.goal_x = None;
            }
            self.typing = false;
        }
        cx.notify();
    }

    /// Where the selection starts and where the caret is.
    pub(crate) fn caret(&self) -> (usize, usize) {
        (self.anchor, self.head)
    }

    #[cfg(test)]
    pub(crate) fn select_range_for_test(
        &mut self,
        anchor: usize,
        head: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.anchor = anchor.min(self.text.len());
        self.set_caret(
            head.min(self.text.len()),
            Affinity::Downstream,
            true,
            window,
            cx,
        );
    }

    pub(crate) fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn new(focus_handle: FocusHandle, mode: Mode, width: f32) -> Self {
        Self {
            mode,
            focus_handle,
            text: String::new(),
            anchor: 0,
            head: 0,
            affinity: Affinity::Downstream,
            goal_x: None,
            composition: None,
            undo: Vec::new(),
            redo: Vec::new(),
            typing: false,
            local_history: false,
            width,
            direction: BaseDirection::Auto,
            layout: None,
            laid_out: String::new(),
            bounds: None,
            first_line: 0,
            drag: DragMode::None,
            logged: None,
            logged_layout: None,
            label: None,
            ink: colors(Theme::new(false)).text,
            bare: false,
            font_size: FONT_SIZE,
            line_height: LINE_HEIGHT,
            visible_lines: match mode {
                Mode::Page | Mode::Zoom | Mode::Search | Mode::Password | Mode::Prefix => 1,
                _ => VISIBLE_LINES,
            },
            min_visible_lines: match mode {
                Mode::Page | Mode::Zoom | Mode::Search | Mode::Prefix => 1,
                _ => VISIBLE_LINES,
            },
            max_visible_lines: None,
            align: TextAlign::Left,
            font_family: None,
            font_features: gpui::FontFeatures::default(),
            disabled: false,
            read_only: false,
            password_too_long: false,
            pdf_password: false,
            max_bytes: None,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Hand one immutable draft to the worker. The engine decides whether
    /// the PDF appearance supports its glyphs, independently of UI fallback.
    pub fn begin_commit(&mut self, cx: &mut Context<Self>) -> Option<String> {
        self.begin_commit_with_empty(false, cx)
    }

    /// Commits a draft that is permitted to save empty text (clearing an
    /// existing sticky note's or markup comment's contents while keeping it).
    pub fn begin_commit_allow_empty(&mut self, cx: &mut Context<Self>) -> Option<String> {
        self.begin_commit_with_empty(true, cx)
    }

    fn begin_commit_with_empty(
        &mut self,
        allow_empty: bool,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if self.mode != Mode::Draft
            || self.composition.is_some()
            || (!allow_empty && self.text.trim().is_empty())
        {
            return None;
        }
        self.mode = Mode::Pending;
        cx.notify();
        Some(self.text.clone())
    }

    /// A refusal leaves selection and local undo history intact for correction.
    pub fn finish_commit(&mut self, accepted: bool, cx: &mut Context<Self>) {
        if self.mode != Mode::Pending {
            return;
        }
        self.mode = Mode::Draft;
        if accepted {
            self.clear(cx);
        } else {
            cx.notify();
        }
    }

    /// Empties a field and its undo history, keeping its kind and focus.
    pub fn clear_text(&mut self, cx: &mut Context<Self>) {
        if self.text.is_empty() || self.mode == Mode::Pending || self.read_only {
            return;
        }
        self.reset();
        cx.notify();
    }

    fn reset(&mut self) {
        if self.mode == Mode::Password {
            self.wipe_secret();
        }
        let mut next = Self::new(self.focus_handle.clone(), self.mode, self.width);
        next.label = self.label.take();
        next.bare = self.bare;
        next.font_size = self.font_size;
        next.line_height = self.line_height;
        next.visible_lines = self.min_visible_lines;
        next.min_visible_lines = self.min_visible_lines;
        next.max_visible_lines = self.max_visible_lines;
        next.ink = self.ink;
        next.align = self.align;
        next.font_family = self.font_family;
        next.font_features = self.font_features.clone();
        next.disabled = self.disabled;
        next.read_only = self.read_only;
        next.pdf_password = self.pdf_password;
        *self = next;
    }

    /// Discard the transaction, including composition and both undo stacks.
    /// A submitted draft belongs to the worker until its reply arrives.
    pub fn clear(&mut self, cx: &mut Context<Self>) -> bool {
        if self.mode != Mode::Draft {
            return false;
        }
        self.reset();
        cx.notify();
        true
    }

    /// Escape applies to the innermost transaction first. Some platforms
    /// consume it in the IME before GPUI dispatches an action.
    fn cancel_note(&mut self, _: &CancelNote, window: &mut Window, cx: &mut Context<Self>) {
        if !self.cancel_composition(window, cx) {
            cx.propagate();
        }
    }

    fn cancel_page(&mut self, _: &CancelPage, window: &mut Window, cx: &mut Context<Self>) {
        if !self.cancel_composition(window, cx) {
            cx.propagate();
        }
    }

    fn cancel_zoom(&mut self, _: &CancelZoom, window: &mut Window, cx: &mut Context<Self>) {
        if !self.cancel_composition(window, cx) {
            cx.propagate();
        }
    }

    fn cancel_password(&mut self, _: &CancelPassword, window: &mut Window, cx: &mut Context<Self>) {
        if !self.cancel_composition(window, cx) {
            cx.propagate();
        }
    }

    fn cancel_search(&mut self, _: &CancelSearch, window: &mut Window, cx: &mut Context<Self>) {
        if !self.cancel_composition(window, cx) {
            cx.propagate();
        }
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    /// Replaces the whole text as one undoable edit, as loading a sample does.
    pub(crate) fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.anchor = 0;
        self.head = self.text.len();
        self.typing = false;
        self.edit(0..self.text.len(), text, window, cx);
        self.set_caret(0, Affinity::Downstream, false, window, cx);
    }

    /// The whole new text from an assistive tool: one undo step, with the caret after it.
    fn accept_value(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.takes_input() || self.composition.is_some() {
            return;
        }
        // A field that keeps its text when it loses focus needs the focus first.
        window.focus(&self.focus_handle, cx);
        let text = self.sanitize_paste(text);
        self.typing = false;
        self.edit(0..self.text.len(), &text, window, cx);
        self.typing = false;
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            text: self.text.clone(),
            anchor: self.anchor,
            head: self.head,
            affinity: self.affinity,
        }
    }

    fn restore(&mut self, snapshot: Snapshot, window: &mut Window, cx: &mut Context<Self>) {
        self.drag = DragMode::None;
        self.text = snapshot.text;
        self.anchor = snapshot.anchor;
        self.head = snapshot.head;
        self.affinity = snapshot.affinity;
        self.composition = None;
        self.goal_x = None;
        window.notify_text_input_changed(&self.focus_handle);
        window.invalidate_character_coordinates();
        cx.notify();
    }

    fn accepts_replacement(
        &mut self,
        range: &Range<usize>,
        value: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.disabled {
            return false;
        }
        match self.mode {
            Mode::Prefix => {
                !value.contains(['\n', '\r'])
                    && self.text[..range.start].chars().count()
                        + value.chars().count()
                        + self.text[range.end..].chars().count()
                        <= 64
            }
            Mode::Password => {
                let too_long = self.pdf_password
                    && self.text.len() - range.len() + value.len()
                        > crate::pilot_edit::MAX_PASSWORD_BYTES;
                if self.password_too_long != too_long {
                    self.password_too_long = too_long;
                    cx.notify();
                }
                !too_long && !value.contains(['\n', '\r'])
            }
            Mode::Page | Mode::Zoom => !value.contains(['\n', '\r']),
            _ => true,
        }
    }

    /// Replaces `range` with `new_text` and records one undo step, merging
    /// consecutive typed characters.
    fn edit(
        &mut self,
        range: Range<usize>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        let room = self.max_bytes.map_or(usize::MAX, |max| {
            max.saturating_sub(self.text.len() - range.len())
        });
        let fits = &new_text[..new_text.floor_char_boundary(room)];
        if fits.is_empty() && !new_text.is_empty() {
            self.cancel_composition(window, cx);
            return;
        }
        let new_text = fits;
        if !self.accepts_replacement(&range, new_text, cx) {
            self.cancel_composition(window, cx);
            return;
        }
        let typed = self.composition.is_none()
            && range.is_empty()
            && !new_text.is_empty()
            && !new_text.contains('\n');
        if self.composition.is_none() {
            if !(typed && self.typing) {
                self.undo.push(self.snapshot());
            }
            self.redo.clear();
        }
        self.typing = typed;
        self.drag = DragMode::None;
        self.text.replace_range(range.clone(), new_text);
        self.commit_composition();
        let caret = range.start + new_text.len();
        self.anchor = caret;
        self.head = caret;
        self.affinity = Affinity::Downstream;
        self.goal_x = None;
        if self.mode == Mode::Probe {
            log::info!(target: "probe", "field edit range={range:?} inserted={new_text:?} len={}", self.text.len());
        }
        window.notify_text_input_changed(&self.focus_handle);
        window.invalidate_character_coordinates();
        cx.notify();
    }

    fn set_caret(
        &mut self,
        offset: usize,
        affinity: Affinity,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.head = offset;
        if !extend {
            self.anchor = offset;
        }
        self.affinity = affinity;
        self.typing = false;
        window.notify_text_selection_changed(&self.focus_handle);
        window.invalidate_character_coordinates();
        cx.notify();
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .rev()
            .find_map(|(index, _)| (index < offset).then_some(index))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .find_map(|(index, _)| (index > offset).then_some(index))
            .unwrap_or(self.text.len())
    }

    /// The words of the text, without the spaces and signs between them.
    fn words(&self) -> impl Iterator<Item = Range<usize>> {
        self.text
            .split_word_bound_indices()
            .filter(|(_, word)| word.chars().any(char::is_alphanumeric))
            .map(|(start, word)| start..start + word.len())
    }

    /// Where a deletion by words from `offset` ends. It follows the text, not the screen, as
    /// Backspace and Delete do. Hidden text shows no words and is one step.
    fn word_step(&self, offset: usize, forward: bool) -> usize {
        let edge = if forward { self.text.len() } else { 0 };
        if self.mode == Mode::Password {
            return edge;
        }
        if forward {
            self.words()
                .map(|word| {
                    if WORD_STEP_ENDS_AT_END {
                        word.end
                    } else {
                        word.start
                    }
                })
                .find(|stop| *stop > offset)
        } else {
            self.words()
                .map(|word| word.start)
                .take_while(|stop| *stop < offset)
                .last()
        }
        .unwrap_or(edge)
    }

    /// Moves by words to the side the arrow points to, as the plain arrow does: on screen, so that a
    /// word of the other direction inside a line is crossed the way it is read there.
    fn by_word(&mut self, right: bool, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = self.current_layout(window) else {
            return;
        };
        let (mut offset, mut affinity) = (self.head, self.affinity);
        if self.mode == Mode::Password {
            // Hidden text shows no words.
            offset = if right { self.text.len() } else { 0 };
        } else {
            let words: Vec<_> = self.words().collect();
            // Lines of opposite directions can lead into each other for ever.
            let mut seen = HashSet::from([(offset, affinity)]);
            loop {
                let next = layout.move_visually(offset, affinity, right);
                if !seen.insert(next) {
                    break;
                }
                let crossed = offset.min(next.0)..offset.max(next.0);
                (offset, affinity) = next;
                let at_start = words.iter().any(|word| word.start == offset);
                let stops = if self.text[crossed].contains('\n') {
                    at_start && !WORD_STEP_ENDS_AT_END
                } else if affinity == Affinity::Downstream {
                    at_start
                } else {
                    // The caret went forward in the text, to the end of a cluster.
                    let at_end = words.iter().any(|word| word.end == offset);
                    // Where the line changes direction the next word's start is elsewhere.
                    let turns = || {
                        let (after, side) = layout.move_visually(offset, affinity, right);
                        side == Affinity::Downstream && after < offset
                    };
                    if WORD_STEP_ENDS_AT_END {
                        at_end
                    } else {
                        at_start || (at_end && turns())
                    }
                };
                if stops {
                    break;
                }
            }
        }
        self.goal_x = None;
        self.set_caret(offset, affinity, extend, window, cx);
    }

    fn delete_word(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled || self.read_only {
            return;
        }
        let mut range = self.selection();
        if range.is_empty() {
            let stop = self.word_step(self.head, forward);
            range = stop.min(self.head)..stop.max(self.head);
        }
        if !range.is_empty() {
            self.typing = false;
            self.edit(range, "", window, cx);
        }
    }

    fn horizontal(
        &mut self,
        right: bool,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.goal_x = None;
        let selection = self.selection();
        if !extend && !selection.is_empty() {
            // Collapse to the side of the selection the arrow points to.
            let Some(layout) = self.layout.clone() else {
                return;
            };
            let start = layout.caret(selection.start, Affinity::Downstream);
            let end = layout.caret(selection.end, Affinity::Upstream);
            let start_is_right = (start.0, start.1) > (end.0, end.1);
            let offset = if right == start_is_right {
                selection.start
            } else {
                selection.end
            };
            return self.set_caret(offset, Affinity::Downstream, false, window, cx);
        }
        let Some(layout) = self.layout.clone() else {
            return;
        };
        let (offset, affinity) = layout.move_visually(self.head, self.affinity, right);
        self.set_caret(offset, affinity, extend, window, cx);
    }

    fn vertical(&mut self, down: bool, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = self.layout.clone() else {
            return;
        };
        let goal = self
            .goal_x
            .unwrap_or_else(|| layout.caret(self.head, self.affinity).1);
        if let Some((offset, affinity)) =
            layout.move_vertically(self.head, self.affinity, goal, down)
        {
            self.set_caret(offset, affinity, extend, window, cx);
        }
        self.goal_x = Some(goal);
    }

    fn line_edge(&mut self, end: bool, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = self.layout.clone() else {
            return;
        };
        let line = &layout.lines[layout.line_for(self.head, self.affinity)];
        let (offset, affinity) = if end {
            (line.range.end, Affinity::Upstream)
        } else {
            (line.range.start, Affinity::Downstream)
        };
        self.goal_x = None;
        self.set_caret(offset, affinity, extend, window, cx);
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(false, false, window, cx);
    }
    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(true, false, window, cx);
    }
    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(false, true, window, cx);
        self.write_primary(cx);
    }
    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(true, true, window, cx);
        self.write_primary(cx);
    }
    fn up(&mut self, _: &Up, window: &mut Window, cx: &mut Context<Self>) {
        self.vertical(false, false, window, cx);
    }
    fn down(&mut self, _: &Down, window: &mut Window, cx: &mut Context<Self>) {
        self.vertical(true, false, window, cx);
    }
    fn select_up(&mut self, _: &SelectUp, window: &mut Window, cx: &mut Context<Self>) {
        self.vertical(false, true, window, cx);
        self.write_primary(cx);
    }
    fn select_down(&mut self, _: &SelectDown, window: &mut Window, cx: &mut Context<Self>) {
        self.vertical(true, true, window, cx);
        self.write_primary(cx);
    }
    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.line_edge(false, false, window, cx);
    }
    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.line_edge(true, false, window, cx);
    }
    fn select_home(&mut self, _: &SelectHome, window: &mut Window, cx: &mut Context<Self>) {
        self.line_edge(false, true, window, cx);
        self.write_primary(cx);
    }
    fn select_end(&mut self, _: &SelectEnd, window: &mut Window, cx: &mut Context<Self>) {
        self.line_edge(true, true, window, cx);
        self.write_primary(cx);
    }

    fn word_left(&mut self, _: &WordLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.by_word(false, false, window, cx);
    }
    fn word_right(&mut self, _: &WordRight, window: &mut Window, cx: &mut Context<Self>) {
        self.by_word(true, false, window, cx);
    }
    fn select_word_left(
        &mut self,
        _: &SelectWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.by_word(false, true, window, cx);
        self.write_primary(cx);
    }
    fn select_word_right(
        &mut self,
        _: &SelectWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.by_word(true, true, window, cx);
        self.write_primary(cx);
    }
    fn delete_word_before(
        &mut self,
        _: &DeleteWordBefore,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_word(false, window, cx);
    }
    fn delete_word_after(
        &mut self,
        _: &DeleteWordAfter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_word(true, window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.select_everything(window, cx);
        self.write_primary(cx);
    }

    /// Selects the whole text, as Ctrl+F leaves the search query.
    pub fn select_everything(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.anchor = 0;
        self.set_caret(self.text.len(), Affinity::Upstream, true, window, cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled || self.read_only {
            return;
        }
        let mut range = self.selection();
        if range.is_empty() {
            range.start = self.previous_boundary(range.start);
        }
        if !range.is_empty() {
            self.typing = false;
            self.edit(range, "", window, cx);
        }
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled || self.read_only {
            return;
        }
        let mut range = self.selection();
        if range.is_empty() {
            range.end = self.next_boundary(range.end);
        }
        if !range.is_empty() {
            self.typing = false;
            self.edit(range, "", window, cx);
        }
    }

    fn newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled || self.read_only || self.mode == Mode::Password {
            return;
        }
        self.edit(self.selection(), "\n", window, cx);
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::Password {
            return;
        }
        let range = self.selection();
        if !range.is_empty() {
            if self.mode == Mode::Probe {
                log::info!(target: "probe", "field copy range={range:?} text={:?}", &self.text[range.clone()]);
            }
            cx.write_to_clipboard(ClipboardItem::new_string(self.text[range].to_string()));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled || self.read_only || self.mode == Mode::Password {
            return;
        }
        let range = self.selection();
        if !range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.text[range.clone()].to_string(),
            ));
            self.edit(range, "", window, cx);
        }
    }

    fn is_single_line(&self) -> bool {
        matches!(
            self.mode,
            Mode::Page | Mode::Zoom | Mode::Search | Mode::Password | Mode::Prefix
        )
    }

    fn sanitize_paste(&self, text: &str) -> String {
        if self.mode == Mode::Password {
            return text.replace(['\r', '\n'], "");
        }
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if self.is_single_line() {
            text.replace('\n', " ")
        } else {
            text
        }
    }

    #[cfg(target_os = "linux")]
    fn write_primary(&self, cx: &App) {
        if self.mode == Mode::Password || self.composition.is_some() {
            return;
        }
        let range = self.selection();
        if !range.is_empty() {
            cx.write_to_primary(ClipboardItem::new_string(self.text[range].to_string()));
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn write_primary(&self, _: &App) {}

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled || self.read_only || self.mode == Mode::Pending {
            return;
        }
        let item = evb_pointer::clipboard::Wanted::Text.read(|| cx.read_from_clipboard());
        if let Some(text) = item.and_then(|item| item.text()) {
            let text = self.sanitize_paste(&text);
            self.typing = false;
            self.edit(self.selection(), &text, window, cx);
            self.typing = false;
        }
    }

    /// Focuses the field, moves the caret to `position`, and inserts the Linux
    /// PRIMARY selection without overwriting an existing selection.
    #[cfg(target_os = "linux")]
    pub(crate) fn paste_primary_at(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled || self.read_only || self.mode == Mode::Pending {
            return;
        }
        window.focus(&self.focus_handle, cx);
        if let Some((offset, affinity)) = self.hit(position) {
            self.goal_x = None;
            self.set_caret(offset, affinity, false, window, cx);
        } else {
            let offset = self.head;
            self.goal_x = None;
            self.set_caret(offset, self.affinity, false, window, cx);
        }
        let item = evb_pointer::clipboard::Wanted::Text.read(|| cx.read_from_primary());
        if let Some(text) = item.and_then(|item| item.text()) {
            let text = self.sanitize_paste(&text);
            if !text.is_empty() {
                self.typing = false;
                let caret = self.head;
                self.edit(caret..caret, &text, window, cx);
                self.typing = false;
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn on_middle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.prevent_default();
        cx.stop_propagation();
        self.paste_primary_at(event.position, window, cx);
    }

    /// Later typing starts its own undo step: one Undo then returns to the text as it is now.
    pub(crate) fn end_undo_step(&mut self) {
        self.typing = false;
    }

    /// Only an inline label can hand history back to the page.
    fn passes_history(&self) -> bool {
        self.mode == Mode::Draft && !self.local_history
    }

    fn pass_history_on(&self, cx: &mut Context<Self>) {
        if self.passes_history() {
            cx.propagate();
        }
    }

    fn undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled || self.read_only {
            return;
        }
        if self.cancel_composition(window, cx) {
            return;
        }
        if let Some(snapshot) = self.undo.pop() {
            self.redo.push(self.snapshot());
            self.typing = false;
            if self.mode == Mode::Probe {
                log::info!(target: "probe", "field undo");
            }
            self.restore(snapshot, window, cx);
        } else {
            self.pass_history_on(cx);
        }
    }

    fn redo(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled || self.read_only {
            return;
        }
        if self.cancel_composition(window, cx) {
            return;
        }
        if let Some(snapshot) = self.redo.pop() {
            self.undo.push(self.snapshot());
            self.typing = false;
            if self.mode == Mode::Probe {
                log::info!(target: "probe", "field redo");
            }
            self.restore(snapshot, window, cx);
        } else {
            self.pass_history_on(cx);
        }
    }

    fn effective_visible_lines(&self, line_count: usize) -> usize {
        match self.max_visible_lines {
            Some(max) => line_count.clamp(self.min_visible_lines, max),
            None => self.visible_lines,
        }
    }

    /// Scroll only far enough to keep the caret visible. The input method
    /// can query new text before its first paint, so use the same calculation
    /// for both sets of coordinates.
    fn first_visible(&self, layout: &Layout<Piece>) -> usize {
        if self.mode == Mode::Paragraph {
            return 0;
        }
        let visible_lines = self.effective_visible_lines(layout.lines.len());
        let caret = layout.line_for(self.head, self.affinity);
        self.first_line.clamp(
            (caret + 1).saturating_sub(visible_lines),
            caret.min(layout.lines.len().saturating_sub(visible_lines)),
        )
    }

    fn line_at(&self, layout: &Layout<Piece>, bounds: Bounds<Pixels>, y: Pixels) -> usize {
        let line = (f32::from(y - bounds.top()) / self.line_height).floor();
        (self.first_line + line.max(0.0) as usize).min(layout.lines.len() - 1)
    }

    fn hit(&self, position: Point<Pixels>) -> Option<(usize, Affinity)> {
        if self.laid_out != self.text {
            return None;
        }
        let (layout, bounds) = (self.layout.as_ref()?, self.bounds?);
        let line = self.line_at(layout, bounds, position.y);
        let scroll_x = self.horizontal_scroll(layout, bounds);
        Some(layout.hit(line, f32::from(position.x - bounds.left()) + scroll_x))
    }

    fn horizontal_scroll(&self, layout: &Layout<Piece>, bounds: Bounds<Pixels>) -> f32 {
        if !self.bare || self.inline_label() || self.mode == Mode::Composer {
            return 0.0;
        }
        let visible = f32::from(bounds.size.width).max(1.0);
        let (left, right, rtl) = layout
            .lines
            .first()
            .and_then(|line| {
                Some((
                    line.clusters.first()?.left,
                    line.clusters.last()?.right,
                    line.rtl,
                ))
            })
            .unwrap_or((0.0, 0.0, false));
        let line_w = right - left;
        if line_w <= visible - 2.0 {
            return if rtl {
                right - (visible - 2.0)
            } else {
                match self.align {
                    TextAlign::Left => 0.0,
                    TextAlign::Center => -((visible - line_w) / 2.0).max(0.0),
                    TextAlign::Right => -(visible - line_w - 2.0).max(0.0),
                }
            };
        }
        let caret_x = layout.caret(self.head, self.affinity).1;
        (caret_x - (visible - 4.0)).max(left)
    }

    fn word_range(&self, offset: usize, affinity: Affinity) -> Range<usize> {
        if self.text.is_empty() {
            return 0..0;
        }
        let probe = if affinity == Affinity::Upstream && offset > 0 {
            self.previous_boundary(offset)
        } else if offset >= self.text.len() {
            self.previous_boundary(self.text.len())
        } else {
            offset
        };
        for (start, seg) in self.text.split_word_bound_indices() {
            let end = start + seg.len();
            if probe >= start && probe < end {
                return start..end;
            }
        }
        offset..offset
    }

    fn line_range(&self, offset: usize, affinity: Affinity) -> Range<usize> {
        if self.is_single_line() {
            return 0..self.text.len();
        }
        let Some(layout) = self.layout.as_ref() else {
            return 0..self.text.len();
        };
        layout.lines[layout.line_for(offset, affinity)]
            .range
            .clone()
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled {
            return;
        }
        window.focus(&self.focus_handle, cx);
        if let Some((offset, affinity)) = self.hit(event.position) {
            self.goal_x = None;
            if self.mode == Mode::Probe {
                log::info!(target: "probe", "field pointer down x={:.1} y={:.1} offset={offset}", f32::from(event.position.x), f32::from(event.position.y));
            }
            if event.click_count >= 3 {
                let range = self.line_range(offset, affinity);
                self.drag = DragMode::Line(range.clone());
                self.anchor = range.start;
                self.set_caret(range.end, Affinity::Upstream, true, window, cx);
                self.write_primary(cx);
            } else if event.click_count == 2 {
                let range = self.word_range(offset, affinity);
                self.drag = DragMode::Word(range.clone());
                self.anchor = range.start;
                self.set_caret(range.end, Affinity::Upstream, true, window, cx);
                self.write_primary(cx);
            } else {
                self.drag = DragMode::Char;
                self.set_caret(offset, affinity, event.modifiers.shift, window, cx);
                if event.modifiers.shift {
                    self.write_primary(cx);
                }
            }
        }
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((offset, affinity)) = self.hit(event.position) else {
            return;
        };
        match self.drag.clone() {
            DragMode::None => {}
            DragMode::Char => {
                if offset != self.head {
                    self.set_caret(offset, affinity, true, window, cx);
                }
            }
            DragMode::Word(base) => {
                let cur = self.word_range(offset, affinity);
                if cur.start < base.start {
                    self.anchor = base.end;
                    self.set_caret(cur.start, Affinity::Downstream, true, window, cx);
                } else {
                    self.anchor = base.start;
                    self.set_caret(cur.end, Affinity::Upstream, true, window, cx);
                }
            }
            DragMode::Line(base) => {
                let cur = self.line_range(offset, affinity);
                if cur.start < base.start {
                    self.anchor = base.end;
                    self.set_caret(cur.start, Affinity::Downstream, true, window, cx);
                } else {
                    self.anchor = base.start;
                    self.set_caret(cur.end, Affinity::Upstream, true, window, cx);
                }
            }
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag != DragMode::None {
            self.drag = DragMode::None;
            self.write_primary(cx);
        }
    }

    fn utf16(&self, offset: usize) -> usize {
        self.text[..offset].encode_utf16().count()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut units = 0;
        for (index, character) in self.text.char_indices() {
            if units >= offset {
                return index;
            }
            units += character.len_utf16();
        }
        self.text.len()
    }

    fn range_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.utf16(range.start)..self.utf16(range.end)
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range.start)..self.offset_from_utf16(range.end)
    }

    /// Measure at the painted size. A fixed-size shape scaled to the current
    /// zoom can wrap the last word onto a line the label did not reserve.
    pub(crate) fn measure_note(&self, window: &mut Window, width_em: f64, em: f32) -> (f64, usize) {
        let layout = self.layout_at(window, (width_em as f32 * em).max(1.), em);
        let widest = layout
            .lines
            .iter()
            .filter_map(|line| Some(line.clusters.last()?.right - line.clusters.first()?.left))
            .fold(0., f32::max);
        // The two-pixel caret straddles the end of the last cluster.
        (f64::from((widest + 1.) / em), layout.lines.len())
    }

    /// A side drag also wraps a selected label without opening its field.
    pub(crate) fn label_lines(window: &Window, text: &str, width_em: f64, em: f32) -> usize {
        lay_out(
            window.text_system(),
            text,
            (width_em as f32 * em).max(1.),
            BaseDirection::Auto,
            None,
            gpui::black(),
            em,
            None,
            &gpui::FontFeatures::default(),
        )
        .lines
        .len()
    }

    fn layout(&self, window: &mut Window) -> Layout<Piece> {
        self.layout_at(window, self.width, self.font_size)
    }

    fn layout_at(&self, window: &mut Window, width: f32, font_size: f32) -> Layout<Piece> {
        if self.mode == Mode::Password {
            return lay_out_masked(
                window.text_system(),
                &self.text,
                self.marked(),
                self.ink,
                font_size,
                self.font_family,
            );
        }
        lay_out(
            window.text_system(),
            &self.text,
            width,
            self.direction,
            self.marked(),
            self.ink,
            font_size,
            self.font_family,
            &self.font_features,
        )
    }

    pub(crate) fn wrapped_lines(&mut self, window: &mut Window) -> usize {
        self.current_layout(window)
            .map_or(1, |layout| layout.lines.len())
    }

    /// The layout of the current text. An input method asks for bounds right
    /// after a preedit change, before the next frame lays it out.
    fn current_layout(&mut self, window: &mut Window) -> Option<Rc<Layout<Piece>>> {
        if self.layout.is_none() || self.laid_out != self.text {
            self.layout = Some(Rc::new(self.layout(window)));
            self.laid_out = self.text.clone();
        }
        self.layout.clone()
    }

    /// One log line per painted state: offsets in UTF-8 and UTF-16, caret
    /// and selection geometry, the marked range and the line breaks.
    /// Cluster edges per line, the field's bounds in the window, and how far
    /// any glyph the platform shaper placed lies outside the clusters it
    /// belongs to. That distance checks the visual order this layout assumes
    /// against the shaper's own output.
    fn log_layout(&mut self, layout: &Layout<Piece>, bounds: Bounds<Pixels>) {
        let (outside, worst) = glyph_outside(layout);
        let lines: Vec<String> = layout
            .lines
            .iter()
            .map(|line| {
                let clusters: Vec<String> = line
                    .clusters
                    .iter()
                    .map(|c| {
                        format!(
                            "{}-{}:{:.1}-{:.1}",
                            c.range.start, c.range.end, c.left, c.right
                        )
                    })
                    .collect();
                format!("[{}]", clusters.join(" "))
            })
            .collect();
        let entry = format!(
            "field layout bounds={:.1},{:.1},{:.1}x{:.1} line_height={LINE_HEIGHT} glyph_outside_cluster_max={outside:.2} lines={}",
            f32::from(bounds.left()),
            f32::from(bounds.top()),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
            lines.join(" "),
        );
        if self.logged_layout.as_deref() != Some(&entry) {
            if outside > 0.5 {
                log::warn!(target: "probe", "field glyph outside its cluster: {worst}");
            }
            log::info!(target: "probe", "{entry}");
            self.logged_layout = Some(entry);
        }
    }

    fn log_state(&mut self, layout: &Layout<Piece>) {
        let selection = self.selection();
        let (line, x) = layout.caret(self.head, self.affinity);
        let rects: Vec<String> = layout
            .selection_rects(&selection)
            .iter()
            .map(|(line, left, right)| format!("{line}:{left:.1}-{right:.1}"))
            .collect();
        let lines: Vec<String> = layout
            .lines
            .iter()
            .map(|line| format!("{:?}", &self.text[line.range.clone()]))
            .collect();
        let state = format!(
            "field state sel={selection:?} utf16={:?} head={} affinity={:?} caret={line}:{x:.1} rects=[{}] marked={:?} width={} direction={:?} lines=[{}]",
            self.range_utf16(&selection),
            self.head,
            self.affinity,
            rects.join(" "),
            self.marked().map(|m| self.range_utf16(m)),
            self.width,
            self.direction,
            lines.join(", "),
        );
        if self.logged.as_deref() != Some(&state) {
            log::info!(target: "probe", "{state}");
            self.logged = Some(state);
        }
    }
}

impl EntityInputHandler for Field {
    fn accepts_text_input(&self, _: &mut Window, cx: &mut Context<Self>) -> bool {
        self.takes_input() && !crate::application::update::sealed(cx)
    }

    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        if self.mode == Mode::Password {
            return None;
        }
        let range = self.range_from_utf16(&range_utf16);
        actual.replace(self.range_utf16(&range));
        Some(self.text[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_utf16(&self.selection()),
            reversed: self.head < self.anchor,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.range_from_utf16(&range_utf16);
        if self.mode == Mode::Probe {
            log::info!(target: "probe", "ime set_selected_range utf16={range_utf16:?}");
        }
        self.anchor = range.start;
        self.set_caret(range.end, Affinity::Downstream, true, window, cx);
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.utf16(self.text.len()))
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked().map(|range| self.range_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::Pending || self.read_only || crate::application::update::sealed(cx) {
            return;
        }
        if self.mode == Mode::Probe {
            log::info!(target: "probe", "ime unmark marked={:?}", self.marked().map(|m| self.range_utf16(m)));
        }
        // Clicking away can accept the preedit without a final replacement.
        // Apply the same byte budget and undo semantics as a typed commit.
        if self.max_bytes.is_some_and(|max| self.text.len() > max)
            && let Some(marked) = self.marked().cloned()
        {
            let value = self.text[marked.clone()].to_owned();
            self.edit(marked, &value, window, cx);
            return;
        }
        self.commit_composition();
        window.notify_text_input_changed(&self.focus_handle);
        window.invalidate_character_coordinates();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled
            || self.read_only
            || self.mode == Mode::Pending
            || crate::application::update::sealed(cx)
        {
            return;
        }
        let range = range_utf16
            .as_ref()
            .map(|range| self.range_from_utf16(range))
            .or(self.marked().cloned())
            .unwrap_or(self.selection());
        if self.mode == Mode::Probe {
            log::info!(target: "probe", "ime commit range_utf16={range_utf16:?} replaced={range:?} text={text:?} composing={}", self.composition.is_some());
        }
        // GPUI on Wayland clears a cancelled preedit by deleting the
        // marked range. An ordinary committed deletion still goes to edit.
        if text.is_empty() && self.marked() == Some(&range) {
            self.cancel_composition(window, cx);
            return;
        }
        self.edit(range, text, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled
            || self.read_only
            || self.mode == Mode::Pending
            || crate::application::update::sealed(cx)
        {
            return;
        }
        let range = range_utf16
            .as_ref()
            .map(|range| self.range_from_utf16(range))
            .or(self.marked().cloned())
            .unwrap_or(self.selection());
        if self.mode == Mode::Probe {
            log::info!(target: "probe", "ime mark range_utf16={range_utf16:?} replaced={range:?} text={new_text:?} selected_utf16={new_selected:?}");
        }
        // XIM sends an empty preedit on cancellation. Deleting it in
        // place would also delete the committed selection it replaced.
        if new_text.is_empty() || !self.accepts_replacement(&range, new_text, cx) {
            self.cancel_composition(window, cx);
            return;
        }
        let marked = range.start..range.start + new_text.len();
        if let Some(composition) = &mut self.composition {
            composition.marked = marked;
        } else {
            self.composition = Some(Composition {
                before: self.snapshot(),
                marked,
            });
            let weak = cx.entity().downgrade();
            let list = &mut cx.default_global::<ActiveCompositions>().0;
            list.retain(|f| f.is_upgradable() && f.entity_id() != weak.entity_id());
            list.push(weak);
        }
        self.typing = false;
        self.drag = DragMode::None;
        self.text.replace_range(range.clone(), new_text);
        let start_utf16 = self.utf16(range.start);
        let inserted = new_text.encode_utf16().count();
        let selected = new_selected
            .map(|s| start_utf16 + s.start.min(inserted)..start_utf16 + s.end.min(inserted))
            .map(|s| self.range_from_utf16(&s))
            .unwrap_or(range.start + new_text.len()..range.start + new_text.len());
        self.anchor = selected.start;
        self.head = selected.end;
        self.affinity = Affinity::Downstream;
        window.notify_text_input_changed(&self.focus_handle);
        window.invalidate_character_coordinates();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.current_layout(window)?;
        let range = self.range_from_utf16(&range_utf16);
        let (line, start) = layout.caret(range.start, Affinity::Downstream);
        let (end_line, end) = layout.caret(range.end, Affinity::Upstream);
        let end = if end_line == line { end } else { start };
        let top = bounds.top() + px(line_y(line, self.first_visible(&layout), self.line_height));
        let scroll_x = self.horizontal_scroll(&layout, bounds);
        let result = Bounds::from_corners(
            point(bounds.left() + px(start.min(end) - scroll_x), top),
            point(
                bounds.left() + px(start.max(end) - scroll_x),
                top + px(self.line_height),
            ),
        );
        if self.mode == Mode::Probe {
            log::info!(target: "probe", "ime bounds utf16={range_utf16:?} -> x={:.1} y={:.1} w={:.1} h={:.1}", f32::from(result.left()), f32::from(result.top()), f32::from(result.size.width), f32::from(result.size.height));
        }
        Some(result)
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        let Some(layout) = self.current_layout(window) else {
            return Vec::new();
        };
        let range = self.range_from_utf16(&range_utf16);
        let first = self.first_visible(&layout);
        let scroll_x = self.horizontal_scroll(&layout, bounds);
        let line_height = self.line_height;
        layout
            .selection_rects(&range)
            .into_iter()
            .map(|(line, left, right)| {
                let top = bounds.top() + px(line_y(line, first, line_height));
                Bounds::from_corners(
                    point(bounds.left() + px(left - scroll_x), top),
                    point(bounds.left() + px(right - scroll_x), top + px(line_height)),
                )
            })
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let (offset, _) = self.hit(position)?;
        Some(self.utf16(offset))
    }
}

impl Field {
    fn marked(&self) -> Option<&Range<usize>> {
        self.composition.as_ref().map(|c| &c.marked)
    }

    fn cancel_composition(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(composition) = self.composition.take() else {
            return false;
        };
        self.restore(composition.before, window, cx);
        if self.mode == Mode::Probe {
            log::info!(target: "probe", "ime cancelled text_unchanged=true");
        }
        true
    }

    fn commit_composition(&mut self) {
        if let Some(Composition { before, .. }) = self.composition.take()
            && before.text != self.text
        {
            if self.mode == Mode::Probe {
                log::info!(target: "probe", "ime finished inserted={}", self.text.len() as isize - before.text.len() as isize);
            }
            self.undo.push(before);
            self.redo.clear();
        }
    }
}

impl Focusable for Field {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Field {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (id, label, context) = match self.mode {
            Mode::Probe => ("probe-field", "Probe text", CONTEXT),
            Mode::Page => ("page-field", "annotations.page", "TextField PageNumber"),
            Mode::Zoom => ("zoom-custom-field", "zoom.custom", "TextField ZoomLevel"),
            Mode::Search => ("search-field", "sidebar.search", "TextField SearchQuery"),
            Mode::Password => (
                "password-field",
                "errors.file.passwordPromptLabel",
                "TextField PasswordField",
            ),
            Mode::Prefix => (
                "label-prefix",
                "pageNumbering.prefix",
                "TextField SearchQuery",
            ),
            Mode::Draft => ("note-field", "", "TextField Note"),
            Mode::Pending => ("note-field", "", "PendingNote"),
            Mode::Paragraph => ("paragraph-field", "", CONTEXT),
            Mode::Composer => ("assistant-input", "assistant.documentPlaceholder", CONTEXT),
        };
        let label = if let Some(own) = &self.label {
            own.clone()
        } else if matches!(
            self.mode,
            Mode::Page | Mode::Zoom | Mode::Search | Mode::Password | Mode::Composer
        ) {
            cx.global::<Settings>()
                .active
                .strings
                .text(label)
                .to_owned()
        } else {
            label.to_owned()
        };
        let access = (window.is_a11y_active() && self.mode != Mode::Password)
            .then(|| Rc::new(accessibility::Text::default()));
        let colors = colors(active_theme(cx));
        if !self.inline_label() {
            self.ink = colors.text;
        }
        let focused = !self.disabled && self.focus_handle.is_focused(window);
        if focused {
            cx.set_global(ActiveField(Some(cx.entity().downgrade())));
        }
        let el = div()
            .id(id)
            .role(match self.mode {
                Mode::Password => Role::PasswordInput,
                Mode::Page | Mode::Zoom | Mode::Search | Mode::Prefix => Role::TextInput,
                Mode::Probe | Mode::Draft | Mode::Pending | Mode::Composer | Mode::Paragraph => {
                    Role::MultilineTextInput
                }
            })
            .aria_label(SharedString::from(label))
            .when(self.mode != Mode::Password, |el| {
                el.aria_value(SharedString::from(self.text.clone()))
            })
            // GPUI keeps one closure per element, so the state and the text share it.
            .a11y_synthetic_children({
                let (disabled, read_only) = (self.disabled, self.is_locked());
                let access = access.clone();
                move |tree| {
                    if disabled {
                        tree.parent_node().set_disabled();
                    }
                    if read_only {
                        tree.parent_node().set_read_only();
                    }
                    #[cfg(test)]
                    tests::REFUSED.set([
                        tree.parent_node().is_disabled(),
                        tree.parent_node().is_read_only(),
                    ]);
                    if let Some(access) = access {
                        access.publish(tree);
                    }
                }
            })
            .when(!self.disabled, |el| {
                el.key_context(context).track_focus(&self.focus_handle)
            })
            .when_some(
                access.clone().filter(|_| !self.disabled),
                |input, access| access.attach(input, cx),
            )
            .when(self.takes_input(), |input| {
                accessibility::accept_value(input, cx)
            })
            .cursor(if self.disabled {
                CursorStyle::Arrow
            } else {
                CursorStyle::IBeam
            })
            .on_action(cx.listener(Self::cancel_note))
            .on_action(cx.listener(Self::cancel_page))
            .on_action(cx.listener(Self::cancel_zoom))
            .on_action(cx.listener(Self::cancel_password))
            .on_action(cx.listener(Self::cancel_search))
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::delete_word_before))
            .on_action(cx.listener(Self::delete_word_after))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::newline))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move));
        #[cfg(target_os = "linux")]
        let el = el.on_mouse_down(MouseButton::Middle, cx.listener(Self::on_middle_mouse_down));
        el.overflow_hidden()
            .when(self.bare, |el| {
                el.flex_1()
                    .min_w_0()
                    .w_full()
                    .when(self.is_single_line(), |el| {
                        // Fill the full inner height inside the wrapper's border so
                        // vertical clipping never cuts descenders ("gjpqy") or tall
                        // uppercase diacritics ("ÄÖÜ") while keeping horizontal
                        // clipping and centered text position unchanged.
                        el.h_full().flex().items_center()
                    })
            })
            .when(!self.bare, |el| {
                el.flex_none()
                    .w(px(self.width + 2.0 * 6.0))
                    .p(px(6.0))
                    .border_1()
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .border_color(if focused {
                        colors.focused_border
                    } else {
                        colors.border
                    })
                    .bg(colors.background)
            })
            .child({
                let text = FieldElement {
                    field: cx.entity(),
                    access,
                    first_line: 0,
                    caret_shown: true,
                };
                if focused && window.is_window_active() && self.anchor == self.head {
                    // Half a second on, half off. Its id starts it anew where the caret moves.
                    text.with_animation(
                        ("caret", self.head),
                        Animation::new(Duration::from_secs(1))
                            .repeat()
                            .with_steps(2),
                        |mut text, half| {
                            text.caret_shown = half < 0.5;
                            text
                        },
                    )
                    .into_any_element()
                } else {
                    text.into_any_element()
                }
            })
    }
}

/// Stable's text field (`AppInput`): the window background, an accented
/// hairline that turns primary with focus, and typed text and caret in the
/// highlighted text colour.
#[derive(Debug, PartialEq)]
struct Colors {
    background: Hsla,
    border: Hsla,
    focused_border: Hsla,
    text: Hsla,
    caret: Hsla,
}

fn colors(theme: Theme) -> Colors {
    Colors {
        background: theme.chrome,
        border: theme.strong_border,
        focused_border: theme.primary,
        text: theme.strong,
        caret: theme.strong,
    }
}

/// The toolkit probe runs without the reader's settings; it stays light.
fn active_theme(cx: &App) -> Theme {
    Theme::new(
        cx.try_global::<Settings>()
            .is_some_and(|settings| settings.active.dark),
    )
}

/// Text runs for a range of `text`: a face per grapheme, and the marked range
/// underlined.
fn text_runs(
    text: &str,
    range: Range<usize>,
    marked: Option<&Range<usize>>,
    color: Hsla,
    fallback_family: Option<&'static str>,
    font_features: &gpui::FontFeatures,
) -> Vec<TextRun> {
    let mut runs: Vec<TextRun> = Vec::new();
    for (offset, grapheme) in text[range.clone()].grapheme_indices(true) {
        let start = range.start + offset;
        let marked = marked.is_some_and(|marked| marked.contains(&start));
        let family = family_for(grapheme.chars().next().unwrap_or(' '), fallback_family);
        match runs.last_mut() {
            Some(run) if run.font.family == family && run.underline.is_some() == marked => {
                run.len += grapheme.len();
            }
            _ => {
                let mut run_font = font(family);
                run_font.features = font_features.clone();
                runs.push(TextRun {
                    len: grapheme.len(),
                    font: run_font,
                    color,
                    background_color: None,
                    underline: marked.then_some(UnderlineStyle {
                        thickness: px(2.0),
                        color: Some(color),
                        wavy: false,
                    }),
                    strikethrough: None,
                });
            }
        }
    }
    runs
}

/// Lays out a password as a single LTR line of bullet (`•`) glyphs while keeping
/// each cluster's logical UTF-8 byte range aligned to the real text for caret
/// movement, selection, hit testing, and editing. Plaintext never enters the shaper.
fn lay_out_masked(
    text_system: &WindowTextSystem,
    text: &str,
    marked: Option<&Range<usize>>,
    color: Hsla,
    font_size: f32,
    fallback_family: Option<&'static str>,
) -> Layout<Piece> {
    let graphemes: Vec<Range<usize>> = text
        .grapheme_indices(true)
        .map(|(offset, cluster)| offset..offset + cluster.len())
        .collect();
    if graphemes.is_empty() {
        return Layout {
            lines: vec![text_layout::Line {
                range: 0..0,
                rtl: false,
                runs: Vec::new(),
                clusters: Vec::new(),
                empty_x: 0.0,
            }],
        };
    }
    let bullet = '•';
    let bullet_len = bullet.len_utf8();
    let masked = "•".repeat(graphemes.len());
    let family = fallback_family.unwrap_or(tokens::FONT_UI[0]);
    let mut runs: Vec<TextRun> = Vec::new();
    for range in &graphemes {
        let is_marked = marked.is_some_and(|m| m.contains(&range.start));
        match runs.last_mut() {
            Some(run) if run.underline.is_some() == is_marked => {
                run.len += bullet_len;
            }
            _ => runs.push(TextRun {
                len: bullet_len,
                font: font(family),
                color,
                background_color: None,
                underline: is_marked.then_some(UnderlineStyle {
                    thickness: px(2.0),
                    color: Some(color),
                    wavy: false,
                }),
                strikethrough: None,
            }),
        }
    }
    let line = text_system.shape_line(masked.clone().into(), px(font_size), &runs, None);
    let glyphs = piece_glyphs(&line);
    let advances = text_layout::grapheme_advances(&masked, &glyphs, f32::from(line.width));
    let mut clusters = Vec::with_capacity(graphemes.len());
    let mut x = 0.0;
    for (range, advance) in graphemes.into_iter().zip(advances) {
        let right = x + advance;
        clusters.push(text_layout::Cluster {
            range,
            left: x,
            right,
            rtl: false,
        });
        x = right;
    }
    let run = text_layout::Run {
        x: 0.0,
        payload: Piece {
            parts: vec![Part {
                x: 0.0,
                start: 0,
                line,
            }],
        },
    };
    Layout {
        lines: vec![text_layout::Line {
            range: 0..text.len(),
            rtl: false,
            runs: vec![run],
            clusters,
            empty_x: 0.0,
        }],
    }
}

/// Lays out `text` with GPUI shaping each directional run one face at a time.
#[allow(clippy::too_many_arguments)]
fn lay_out(
    text_system: &WindowTextSystem,
    text: &str,
    width: f32,
    direction: BaseDirection,
    marked: Option<&Range<usize>>,
    color: Hsla,
    font_size: f32,
    fallback_family: Option<&'static str>,
    font_features: &gpui::FontFeatures,
) -> Layout<Piece> {
    text_layout::layout(text, width, direction, &mut |text, range, rtl| {
        // One shape per face, ordered here: GPUI's Linux shaper puts the faces
        // of one right-to-left word in logical order.
        let mut faces: Vec<Range<usize>> = Vec::new();
        for (offset, grapheme) in text[range.clone()].grapheme_indices(true) {
            let start = range.start + offset;
            let family = family_for(grapheme.chars().next().unwrap_or(' '), fallback_family);
            match faces.last_mut() {
                Some(face)
                    if family_for(
                        text[face.start..].chars().next().unwrap_or(' '),
                        fallback_family,
                    ) == family =>
                {
                    face.end = start + grapheme.len();
                }
                _ => faces.push(start..start + grapheme.len()),
            }
        }
        let mut advances = Vec::new();
        let mut shaped: Vec<(usize, f32, ShapedLine)> = Vec::new();
        for face in faces {
            let mut runs = text_runs(
                text,
                face.clone(),
                marked,
                color,
                fallback_family,
                font_features,
            );
            let piece = &text[face.clone()];
            // Platform shapers run their own bidi pass. Marks on both sides
            // keep a right-to-left piece right-to-left there, which a piece of
            // only spaces and brackets would not be.
            let shaped_text = if rtl {
                let mark = TextRun {
                    len: RLM.len_utf8(),
                    underline: None,
                    ..runs[0].clone()
                };
                runs.insert(0, mark.clone());
                runs.push(mark);
                format!("{RLM}{piece}{RLM}")
            } else {
                piece.to_string()
            };
            let line = text_system.shape_line(shaped_text.into(), px(font_size), &runs, None);
            // CoreText hangs the trailing spaces of a right-to-left line left
            // of x = 0; its width includes them.
            let glyphs = piece_glyphs(&line);
            let shift = -glyphs.iter().map(|glyph| glyph.1).fold(0.0, f32::min);
            let glyphs: Vec<(usize, f32)> =
                glyphs.into_iter().map(|(i, x)| (i, x + shift)).collect();
            advances.extend(text_layout::grapheme_advances(
                piece,
                &glyphs,
                f32::from(line.width),
            ));
            shaped.push((face.start, shift, line));
        }
        if rtl {
            shaped.reverse();
        }
        let mut parts = Vec::new();
        let mut x = 0.0;
        for (start, shift, line) in shaped {
            let width = f32::from(line.width);
            parts.push(Part {
                x: x + shift,
                start,
                line,
            });
            x += width;
        }
        Shaped {
            advances,
            width: x,
            payload: Piece { parts },
        }
    })
}

/// How far any glyph the platform shaper placed lies outside the clusters it
/// belongs to, and which one. This checks the visual order the layout assumes
/// against the shaper's own output.
fn glyph_outside(layout: &Layout<Piece>) -> (f32, String) {
    let mut outside = 0.0f32;
    let mut worst = String::new();
    for line in &layout.lines {
        for (run, part) in line
            .runs
            .iter()
            .flat_map(|run| run.payload.parts.iter().map(move |part| (run, part)))
        {
            let glyphs = piece_glyphs(&part.line);
            let mark = if part.line.text.starts_with(RLM) {
                RLM.len_utf8()
            } else {
                0
            };
            let len = part.line.text.len() - 2 * mark;
            for (index, x) in &glyphs {
                let end = glyphs
                    .iter()
                    .map(|(i, _)| *i)
                    .filter(|i| i > index)
                    .min()
                    .unwrap_or(len);
                let bytes = part.start + index..part.start + end;
                let covering = line
                    .clusters
                    .iter()
                    .filter(|c| c.range.start < bytes.end && bytes.start < c.range.end);
                let (left, right) = covering.fold((f32::MAX, f32::MIN), |(l, r), c| {
                    (l.min(c.left), r.max(c.right))
                });
                let x = run.x + part.x + x;
                if left <= right {
                    let distance = (left - x).max(x - right).max(0.0);
                    if distance > outside {
                        let raw: Vec<String> = part
                            .line
                            .runs
                            .iter()
                            .flat_map(|r| r.glyphs.iter())
                            .map(|g| format!("{}@{:.1}", g.index, f32::from(g.position.x)))
                            .collect();
                        worst = format!(
                            "part {:?} at {:.1}, glyph byte {} at {x:.1} outside {left:.1}-{right:.1}; shaped width {:.1}, glyphs {}",
                            part.line.text,
                            run.x + part.x,
                            bytes.start,
                            f32::from(part.line.width),
                            raw.join(" ")
                        );
                    }
                    outside = outside.max(distance);
                }
            }
        }
    }
    (outside, worst)
}

const RLM: char = '\u{200f}';

/// A directional piece of a line, shaped one face at a time.
struct Piece {
    parts: Vec<Part>,
}

struct Part {
    /// Origin of the shaped line within the piece.
    x: f32,
    /// First byte in the text.
    start: usize,
    line: ShapedLine,
}

/// Byte indices and x positions of a shaped piece's glyphs, without the marks
/// around a right-to-left piece.
fn piece_glyphs(line: &ShapedLine) -> Vec<(usize, f32)> {
    let mark = if line.text.starts_with(RLM) {
        RLM.len_utf8()
    } else {
        0
    };
    let len = line.text.len() - 2 * mark;
    line.runs
        .iter()
        .flat_map(|run| run.glyphs.iter())
        .filter(|glyph| (mark..mark + len).contains(&glyph.index))
        .map(|glyph| (glyph.index - mark, f32::from(glyph.position.x)))
        .collect()
}

fn line_y(line: usize, first: usize, line_height: f32) -> f32 {
    line_height * (line as f32 - first as f32)
}

struct FieldElement {
    first_line: usize,
    field: Entity<Field>,
    access: Option<Rc<accessibility::Text>>,
    caret_shown: bool,
}

impl Element for FieldElement {
    type RequestLayoutState = ();
    type PrepaintState = Rc<Layout<Piece>>;

    fn id(&self) -> Option<ElementId> {
        Some("field-text".into())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let field = self.field.read(cx);
        let mut style = Style::default();
        if field.bare {
            style.size.width = gpui::relative(1.0).into();
        } else {
            style.size.width = px(field.width).into();
        }
        let lines = if field.mode == Mode::Paragraph {
            field.layout(window).lines.len().max(1)
        } else if field.max_visible_lines.is_some() {
            field.effective_visible_lines(field.layout(window).lines.len())
        } else {
            field.visible_lines
        };
        style.size.height = px(field.line_height * lines as f32).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let field = self.field.read(cx);
        let layout = field.layout(window);
        self.first_line = field.first_visible(&layout);
        if let Some(access) = &self.access {
            let scroll_x = field.horizontal_scroll(&layout, bounds);
            access.prepare(
                field,
                &layout,
                bounds,
                self.first_line,
                scroll_x,
                window.scale_factor(),
            );
        }
        Rc::new(layout)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        layout: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let field = self.field.read(cx);
        let focus_handle = field.focus_handle.clone();
        let disabled = field.disabled;
        let selection = field.selection();
        let line_height = field.line_height;
        let caret_color = if field.inline_label() {
            field.ink
        } else {
            colors(active_theme(cx)).caret
        };
        let scroll_x = field.horizontal_scroll(layout, bounds);
        let caret = layout.caret(field.head, field.affinity);
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.field.clone()),
            cx,
        );
        let line_top = |line| bounds.top() + px(line_y(line, self.first_line, line_height));
        let visible_count = if field.mode == Mode::Paragraph {
            layout.lines.len().max(1)
        } else {
            field.effective_visible_lines(layout.lines.len())
        };
        let visible = self.first_line..self.first_line + visible_count;
        for (line, left, right) in layout.selection_rects(&selection) {
            if !visible.contains(&line) {
                continue;
            }
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.left() + px(left - scroll_x), line_top(line)),
                    size(px(right - left), px(line_height)),
                ),
                rgba(0x3a7bd555),
            ));
        }
        for (index, line) in layout
            .lines
            .iter()
            .enumerate()
            .skip(self.first_line)
            .take(visible_count)
        {
            for run in &line.runs {
                for part in &run.payload.parts {
                    let origin = point(
                        bounds.left() + px(run.x + part.x - scroll_x),
                        line_top(index),
                    );
                    part.line
                        .paint(origin, px(line_height), TextAlign::Left, None, window, cx)
                        .ok();
                }
            }
        }
        if self.caret_shown && focus_handle.is_focused(window) && !disabled && selection.is_empty()
        {
            window.paint_quad(fill(
                Bounds::new(
                    point(
                        bounds.left() + px(caret.1 - scroll_x - 1.0),
                        line_top(caret.0),
                    ),
                    size(px(2.0), px(line_height)),
                ),
                caret_color,
            ));
        }
        let layout = layout.clone();
        self.field.update(cx, |field, _| {
            if field.mode == Mode::Probe {
                field.log_layout(&layout, bounds);
                field.log_state(&layout);
            }
            field.first_line = self.first_line;
            field.layout = Some(layout);
            field.laid_out = field.text.clone();
            field.bounds = Some(bounds);
        });
    }
}

#[cfg(test)]
pub(crate) fn test_text_system() -> std::sync::Arc<dyn gpui::PlatformTextSystem> {
    // The macOS platform must be created on the main thread; its text
    // system need not be.
    #[cfg(target_os = "macos")]
    let platform_text = std::sync::Arc::new(gpui_platform_apple::AppleTextSystem::new());
    // A headless Windows platform has no real text system.
    #[cfg(target_os = "windows")]
    let platform_text = gpui_platform::current_platform(false).text_system();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let platform_text = gpui_platform::current_platform(true).text_system();
    platform_text
}

/// The GPUI test harness stands in for a platform input method where a lane
/// cannot drive one with real input (section 18): it makes the calls GPUI's
/// platform adapters make for a Japanese composition.
#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};

    thread_local! {
        /// Whether the last published field was disabled and read-only.
        pub(super) static REFUSED: std::cell::Cell<[bool; 2]> = const { std::cell::Cell::new([false; 2]) };
    }

    fn compose(field: &Entity<Field>, cx: &mut VisualTestContext, steps: &[(&str, usize)]) {
        for (text, caret) in steps {
            cx.update(|window, cx| {
                field.update(cx, |field, cx| {
                    field.replace_and_mark_text_in_range(
                        None,
                        text,
                        Some(*caret..*caret),
                        window,
                        cx,
                    )
                })
            });
        }
    }

    fn text(field: &Entity<Field>, cx: &mut VisualTestContext) -> String {
        cx.update(|_, cx| field.read(cx).text().to_string())
    }

    /// Exercise the same child-to-parent action dispatch used by the reader.
    struct NoteHost {
        field: Entity<Field>,
        submitted: Option<String>,
        escaped: usize,
    }

    impl Render for NoteHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .on_action(cx.listener(|host, _: &CommitNote, _, cx| {
                    host.submitted = host.field.update(cx, Field::begin_commit);
                }))
                // As the reader, Escape keeps the draft; the reader adds a changed one.
                .on_action(cx.listener(|host, _: &CancelNote, _, _| {
                    host.escaped += 1;
                }))
                .child(self.field.clone())
        }
    }

    /// A dark window's field draws Stable's dark input, not a white box with
    /// a red caret.
    #[gpui::test]
    fn the_field_takes_the_active_theme(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install(cx);
            let mut settings = Settings::load(None);
            settings.active.dark = true;
            cx.set_global(settings);
        });
        let (field, cx) = cx.add_window_view(|_, cx| Field::search("", cx));
        cx.run_until_parked();
        let dark = colors(Theme::new(true));
        assert_eq!(dark.background, rgba(0x222321ff).into());
        assert_eq!(dark.border, rgba(0xa6a39cff).into());
        assert_eq!(dark.focused_border, rgba(0xb3cde4ff).into());
        assert_eq!((dark.text, dark.caret), (gpui::white(), gpui::white()));
        assert_eq!(cx.update(|_, cx| field.read(cx).ink), gpui::white());
        let light = colors(Theme::new(false));
        assert_eq!(light.background, rgba(0xfcfbf8ff).into());
        assert_eq!(light.caret, rgba(0x222321ff).into());
    }

    /// Dictation hands over the whole text through the accessibility tree.
    #[gpui::test]
    fn an_assistive_tool_can_set_the_text(cx: &mut TestAppContext) {
        fn takes_text(cx: &mut VisualTestContext) -> bool {
            cx.run_until_parked();
            cx.update(|window, _| {
                let nodes = crate::ui::a11y_nodes(window);
                let field = nodes
                    .values()
                    .find(|node| node["aria"]["role"] == "MultilineTextInput")
                    .expect("the field is in the tree");
                field["aria"]["on_action"]
                    .as_array()
                    .is_some_and(|actions| actions.iter().any(|action| action == "SetValue"))
            })
        }
        cx.update(|cx| {
            install(cx);
            cx.set_global(Settings::load(None));
        });
        let (field, cx) = cx.add_window_view(|_, cx| Field::composer(280., cx));
        cx.simulate_accessibility_activation();
        assert!(takes_text(cx));

        let say = |text: &str, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                field.update(cx, |field, cx| field.accept_value(text, window, cx));
            });
        };
        say("first words", cx);
        say("first words, then more", cx);
        assert_eq!(text(&field, cx), "first words, then more");
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                assert!(field.focus_handle.is_focused(window));
                assert_eq!(field.caret(), (22, 22));
                field.undo(&Undo, window, cx);
                assert_eq!(
                    field.text(),
                    "first words",
                    "each dictation is one undo step"
                );
            });
        });

        compose(&field, cx, &[("に", 1)]);
        let composing = text(&field, cx);
        say("lost", cx);
        assert_eq!(text(&field, cx), composing, "a composition is left alone");
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.unmark_text(window, cx);
                field.set_read_only(true, cx);
            });
        });
        assert!(
            !takes_text(cx),
            "a field that cannot be edited does not offer it"
        );
        say("lost", cx);
        assert_eq!(text(&field, cx), composing);
    }

    #[gpui::test]
    fn an_assistive_tool_is_told_what_a_field_refuses(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install(cx);
            cx.set_global(Settings::load(None));
        });
        let (field, cx) = cx.add_window_view(|_, cx| Field::note("a note", "Text".into(), cx));
        cx.simulate_accessibility_activation();
        // Whether it takes a value and a selection, and is disabled and read-only. GPUI's test tree
        // does not show the last two, so they are read from the node as it is published.
        let told = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, _| {
                let nodes = crate::ui::a11y_nodes(window);
                let node = nodes
                    .values()
                    .find(|node| node["aria"]["role"] == "MultilineTextInput")
                    .expect("the field is in the tree");
                let offers = |name: &str| {
                    node["aria"]["on_action"]
                        .as_array()
                        .is_some_and(|actions| actions.iter().any(|action| action == name))
                };
                let [disabled, read_only] = REFUSED.get();
                [
                    offers("SetValue"),
                    offers("SetTextSelection"),
                    disabled,
                    read_only,
                ]
            })
        };
        assert_eq!(told(cx), [true, true, false, false]);

        field.update(cx, |field, cx| {
            assert!(!field.is_locked());
            assert!(field.begin_commit(cx).is_some());
            assert!(field.is_locked());
        });
        assert_eq!(told(cx), [false, true, false, true]);

        field.update(cx, |field, cx| {
            field.finish_commit(false, cx);
            assert!(!field.is_locked());
            field.set_disabled(true, None, cx);
        });
        assert_eq!(told(cx), [false, false, true, false]);
    }

    #[gpui::test]
    fn text_set_for_a_one_line_field_stays_on_one_line(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install(cx);
            cx.set_global(Settings::load(None));
        });
        let (field, cx) = cx.add_window_view(|_, cx| Field::search("old", cx));
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.accept_value("two\r\nlines", window, cx)
            });
        });
        assert_eq!(text(&field, cx), "two lines");
    }

    #[gpui::test]
    fn composer_grows_from_one_line_to_eight(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install(cx);
            cx.set_global(Settings::load(None));
        });
        let (field, cx) = cx.add_window_view(|_, cx| Field::composer(280.0, cx));
        for (input, height) in [
            ("", 20.0),
            ("one\ntwo\nthree", 60.0),
            (&"line\n".repeat(12), 160.0),
        ] {
            cx.update(|window, cx| {
                field.update(cx, |field, cx| field.set_text(input, window, cx));
            });
            cx.run_until_parked();
            assert_eq!(
                cx.update(|_, cx| field.read(cx).bounds.unwrap().size.height),
                px(height),
            );
        }
    }

    #[gpui::test]
    fn note_admission_and_cancellation_are_transaction_boundaries(cx: &mut TestAppContext) {
        cx.update(install);
        let (host, cx) = cx.add_window_view(|window, cx| {
            let field = cx.new(|cx| Field::note("", "Text".into(), cx));
            window.focus(&field.focus_handle(cx), cx);
            NoteHost {
                field,
                submitted: None,
                escaped: 0,
            }
        });
        let field = cx.update(|_, cx| host.read(cx).field.clone());
        let submit = if cfg!(target_os = "macos") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        };
        let undo = if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        };
        let submitted =
            |cx: &mut VisualTestContext| cx.update(|_, cx| host.read(cx).submitted.clone());
        cx.simulate_keystrokes(submit);
        assert_eq!(submitted(cx), None);

        let supported = "ܫܠܳܡܳܐ 123 עולם abc";
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_text_in_range(None, supported, window, cx);
            })
        });
        compose(&field, cx, &[("に", 1)]);
        cx.simulate_keystrokes("escape");
        assert_eq!(text(&field, cx), supported, "cancel only the preedit");
        assert_eq!(cx.update(|_, cx| host.read(cx).escaped), 0);
        compose(&field, cx, &[("に", 1), ("日本語", 3)]);
        cx.simulate_keystrokes(submit);
        assert_eq!(submitted(cx), None, "preedit cannot enter document history");
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_text_in_range(None, "日本語", window, cx);
            })
        });
        let unsupported = format!("{supported}日本語");
        cx.simulate_keystrokes(submit);
        assert_eq!(submitted(cx), Some(unsupported.clone()));
        cx.simulate_keystrokes("backspace enter escape");
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                assert_eq!(field.begin_commit(cx), None);
                assert!(!field.clear(cx));
                field.replace_text_in_range(None, "late", window, cx);
                field.finish_commit(false, cx);
            })
        });
        assert_eq!(text(&field, cx), unsupported, "refused draft retained");
        cx.simulate_keystrokes(undo);
        assert_eq!(text(&field, cx), supported);
        cx.simulate_keystrokes(submit);
        assert_eq!(submitted(cx).as_deref(), Some(supported));
        cx.update(|_, cx| field.update(cx, |field, cx| field.finish_commit(true, cx)));
        cx.simulate_keystrokes(undo);
        assert_eq!(text(&field, cx), "", "no undo across accepted edits");

        cx.simulate_keystrokes("enter");
        assert_eq!(text(&field, cx), "\n");
        cx.simulate_keystrokes("escape");
        assert_eq!(cx.update(|_, cx| host.read(cx).escaped), 1);
        assert_eq!(text(&field, cx), "\n", "Escape keeps the draft");
        cx.simulate_keystrokes(undo);
        assert_eq!(text(&field, cx), "", "and its undo history");
    }

    #[gpui::test]
    fn note_scroll_keeps_platform_and_pointer_coordinates_together(cx: &mut TestAppContext) {
        let (field, cx) = cx.add_window_view(|_, cx| Field::note("", "Text".into(), cx));
        let content = "1\n2\n3\n4\n5\n6";
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                window.focus(&field.focus_handle, cx);
                field.replace_text_in_range(None, content, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                let bounds = field.bounds.expect("painted field");
                let caret = field.bounds_for_range(11..11, bounds, window, cx).unwrap();
                assert_eq!(caret.bottom(), bounds.bottom());
                let top_left = bounds.origin + point(px(0.), px(1.));
                assert_eq!(
                    field.character_index_for_point(top_left, window, cx),
                    Some(2)
                );
                field.set_selected_text_range(0..0, window, cx);
                let caret = field.bounds_for_range(0..0, bounds, window, cx).unwrap();
                assert_eq!(caret.top(), bounds.top());
            })
        });
    }

    /// This platform's GPUI text system (CoreText, DirectWrite or
    /// cosmic-text) shapes the section 8.2 vectors. Every glyph must land in
    /// the cluster the layout gave it, and right-to-left text must wrap in
    /// logical order. CI runs this on every desktop target.
    #[test]
    fn platform_shaping_agrees_with_the_layout() {
        let platform_text = test_text_system();
        let text_system = std::sync::Arc::new(gpui::TextSystem::new(platform_text));
        text_system
            .add_fonts(freetext_fonts())
            .expect("the FreeText faces load");
        let text_system = WindowTextSystem::new(text_system);
        for (name, sample) in crate::probe::SAMPLES {
            for width in [200.0, 240.0, 360.0] {
                for direction in [BaseDirection::Auto, BaseDirection::Ltr, BaseDirection::Rtl] {
                    let layout = lay_out(
                        &text_system,
                        sample,
                        width,
                        direction,
                        None,
                        gpui::black(),
                        FONT_SIZE,
                        None,
                        &gpui::FontFeatures::default(),
                    );
                    let (outside, worst) = glyph_outside(&layout);
                    assert!(outside < 0.5, "{name}, {width} px, {direction:?}: {worst}");
                }
            }
        }
        let arabic = crate::probe::SAMPLES[0].1;
        let layout = lay_out(
            &text_system,
            arabic,
            200.0,
            BaseDirection::Auto,
            None,
            gpui::black(),
            FONT_SIZE,
            None,
            &gpui::FontFeatures::default(),
        );
        let first_line = &layout.lines[0];
        let rightmost = first_line
            .clusters
            .iter()
            .max_by(|a, b| a.right.total_cmp(&b.right))
            .expect("a first line");
        assert!(layout.lines.len() >= 3);
        assert!(arabic[first_line.range.clone()].starts_with("هذا نص"));
        assert_eq!(rightmost.range.start, 0);
        assert!((rightmost.right - 200.0).abs() < 0.01);
    }

    #[gpui::test]
    fn local_undo_and_redo_cannot_revert_a_linked_paragraph(cx: &mut TestAppContext) {
        let (field, cx) =
            cx.add_window_view(|_, cx| Field::paragraph("Helo Wold", "Paragraph".into(), 300., cx));
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.set_text("Help Wold", window, cx);
                field.set_text("Help Words", window, cx);
                field.undo(&Undo, window, cx);
                assert_eq!(field.text(), "Help Wold");

                field.sync_text("Help Word", false, None, cx);
                field.redo(&Redo, window, cx);
                assert_eq!(field.text(), "Help Word");
                field.undo(&Undo, window, cx);
                assert_eq!(field.text(), "Help Word");
            });
        });
    }

    #[gpui::test]
    fn preedit_cancellation_restores_replaced_text_and_preserves_redo(cx: &mut TestAppContext) {
        let (field, cx) = cx.add_window_view(|_, cx| Field::probe(cx));
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.set_text("apple", window, cx);
                field.anchor = 5;
                field.head = 3;
                field.replace_text_in_range(None, "s", window, cx);
                field.undo(&Undo, window, cx);
            })
        });
        for cancel in ["empty preedit", "delete marked text", "undo"] {
            compose(&field, cx, &[("に", 1), ("日本語", 3)]);
            assert_eq!(text(&field, cx), "app日本語");
            cx.update(|window, cx| {
                field.update(cx, |field, cx| {
                    match cancel {
                        "empty preedit" => {
                            field.replace_and_mark_text_in_range(None, "", None, window, cx)
                        }
                        "delete marked text" => {
                            field.replace_text_in_range(Some(3..6), "", window, cx)
                        }
                        _ => field.undo(&Undo, window, cx),
                    }
                    assert_eq!(field.entry(), Some("apple"));
                    assert_eq!((field.anchor, field.head), (5, 3));
                })
            });
        }
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.redo(&Redo, window, cx);
                assert_eq!(field.entry(), Some("apps"));
                field.replace_text_in_range(Some(0..1), "", window, cx);
                assert_eq!(field.entry(), Some("pps"));
            })
        });
    }

    #[gpui::test]
    fn japanese_composition_commits_once_and_cancels_once(cx: &mut TestAppContext) {
        let (field, cx) = cx.add_window_view(|_, cx| Field::probe(cx));
        cx.update(|window, cx| field.update(cx, |field, cx| field.set_text("ab", window, cx)));
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.anchor = 1;
                field.head = 1;
                window.focus(&field.focus_handle, cx);
            })
        });

        // に → 日本 → 日本語, then the input method commits.
        compose(&field, cx, &[("に", 1), ("日本", 2), ("日本語", 3)]);
        let marked = cx
            .update(|window, cx| field.update(cx, |field, cx| field.marked_text_range(window, cx)));
        assert_eq!(marked, Some(1..4));
        assert_eq!(text(&field, cx), "a日本語b");
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_text_in_range(None, "日本語", window, cx)
            })
        });
        assert_eq!(text(&field, cx), "a日本語b");
        let state = cx.update(|_, cx| {
            let field = field.read(cx);
            (field.marked().cloned(), field.selection(), field.undo.len())
        });
        assert_eq!(
            state,
            (None, 10..10, 2),
            "one undo step for the whole composition"
        );

        // A second composition that the user cancels leaves no trace.
        compose(&field, cx, &[("に", 1)]);
        assert_eq!(text(&field, cx), "a日本語にb");
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, "", None, window, cx)
            })
        });
        assert_eq!(text(&field, cx), "a日本語b");
        let undo_steps = cx.update(|_, cx| field.read(cx).undo.len());
        assert_eq!(undo_steps, 2);

        // Undo removes the committed composition in one step.
        cx.update(|window, cx| field.update(cx, |field, cx| field.undo(&Undo, window, cx)));
        assert_eq!(text(&field, cx), "ab");
    }

    #[gpui::test]
    fn the_hex_field_is_as_large_as_the_text_beside_it(cx: &mut TestAppContext) {
        let (field, cx) = cx.add_window_view(|_, cx| Field::hex("#3b82f6", "Hex".to_owned(), cx));
        let size = cx.update(|_, cx| field.read(cx).font_size);
        // The picker's label and buttons use `text_sm`.
        let beside = cx.update(|window, _| f32::from(window.rem_size()) * 0.875);
        assert_eq!(size, beside);
    }

    #[gpui::test]
    fn inline_search_clear_preserves_bare_style_and_horizontal_scroll(cx: &mut TestAppContext) {
        let (field, cx) = cx
            .add_window_view(|_, cx| Field::inline_search("first query", "Search".to_owned(), cx));
        let before = cx.update(|_, cx| {
            let f = field.read(cx);
            (f.bare, f.font_size, f.line_height)
        });
        assert!(before.0, "inline_search must start bare");

        // R12.2: clearing an inline search field must preserve its bare/inline
        // style so the next long query keeps scrolling horizontally inside the
        // wrapper frame instead of reverting to boxed 20px mode.
        cx.update(|_, cx| field.update(cx, |f, cx| f.clear_text(cx)));
        let after = cx.update(|_, cx| {
            let f = field.read(cx);
            (f.bare, f.font_size, f.line_height, f.text().to_owned())
        });
        assert_eq!(after.0, before.0, "clear_text must preserve bare mode");
        assert_eq!(after.1, before.1, "clear_text must preserve font_size");
        assert_eq!(after.2, before.2, "clear_text must preserve line_height");
        assert!(after.3.is_empty());

        let long_query = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let scroll_x = cx.update(|window, cx| {
            field.update(cx, |f, cx| {
                f.replace_text_in_range(None, long_query, window, cx);
                let layout = f.layout(window);
                let narrow = Bounds::new(point(px(0.), px(0.)), size(px(120.), px(20.)));
                f.horizontal_scroll(&layout, narrow)
            })
        });
        assert!(
            scroll_x > 0.0,
            "a long query typed after clear_text must still scroll horizontally (got {scroll_x})"
        );
    }

    #[gpui::test]
    fn inline_search_shows_rtl_text_and_keeps_ltr_scroll_offsets(cx: &mut TestAppContext) {
        let long_query = "Long search query".repeat(8);
        for (query, rtl) in [
            ("שלום", true),
            ("Word", false),
            (long_query.as_str(), false),
        ] {
            let (field, cx) =
                cx.add_window_view(|_, cx| Field::inline_search(query, "Search".to_owned(), cx));
            cx.update(|window, cx| {
                field.update(cx, |field, _| {
                    field.head = query.len();
                    let layout = field.layout(window);
                    let bounds = Bounds::new(point(px(0.), px(0.)), size(px(120.), px(20.)));
                    let right = layout.lines[0].clusters.last().unwrap().right;
                    let scroll = field.horizontal_scroll(&layout, bounds);
                    if rtl {
                        assert_eq!(right - scroll, 118.0);
                    } else if right <= 118.0 {
                        assert_eq!(scroll, 0.0);
                    } else {
                        assert_eq!(
                            scroll,
                            (layout.caret(field.head, field.affinity).1 - 116.0).max(0.0)
                        );
                    }
                });
            });
        }
    }

    #[gpui::test]
    fn password_field_shapes_only_bullets_and_maps_multibyte_clusters(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            install(cx);
        });
        let (field, cx) = cx.add_window_view(|_, cx| Field::password("Password".to_owned(), cx));
        let secret = "aé🔒ж";
        cx.update(|window, cx| {
            field.update(cx, |f, cx| {
                window.focus(&f.focus_handle, cx);
                f.replace_text_in_range(None, secret, window, cx);
                let layout = f.layout(window);
                assert_eq!(layout.lines.len(), 1);
                let line = &layout.lines[0];
                assert_eq!(line.range, 0..secret.len());
                assert_eq!(line.clusters.len(), 4);
                assert_eq!(line.clusters[0].range, 0..1);
                assert_eq!(line.clusters[1].range, 1..3);
                assert_eq!(line.clusters[2].range, 3..7);
                assert_eq!(line.clusters[3].range, 7..9);
                let painted = &line.runs[0].payload.parts[0].line.text;
                assert_eq!(painted.as_ref(), "••••");
                assert!(!painted.contains('a') && !painted.contains('ж'));
                let secret_out = f.take_secret(window, cx);
                assert_eq!(secret_out.chars(), 4);
                assert!(f.text().is_empty());
                assert!(f.undo.is_empty());
                assert!(f.redo.is_empty());
            });
        });
    }

    #[gpui::test]
    fn the_word_keys_move_select_and_delete_by_words(cx: &mut TestAppContext) {
        cx.update(install);
        let (field, cx) = cx.add_window_view(|_, cx| Field::note("", "Text".into(), cx));
        cx.update(|window, cx| window.focus(&field.focus_handle(cx), cx));
        let mac = cfg!(target_os = "macos");
        let key = |key: &str| format!("{}-{key}", if mac { "alt" } else { "ctrl" });
        let fill = |value: &str, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                field.update(cx, |field, cx| field.set_text(value, window, cx));
            });
            cx.run_until_parked();
        };
        let press = |name: &str, cx: &mut VisualTestContext| {
            cx.simulate_keystrokes(&key(name));
            cx.run_until_parked();
            cx.update(|_, cx| field.read(cx).caret())
        };

        // Bytes: "one" 0..3, "два" 5..11, "three" 12..17.
        fill("one, два three", cx);
        cx.simulate_keystrokes("end");
        assert_eq!(press("left", cx), (12, 12));
        assert_eq!(press("left", cx), (5, 5));
        assert_eq!(press("left", cx), (0, 0));
        assert_eq!(press("left", cx), (0, 0));
        let stops = if mac { [3, 11, 17] } else { [5, 12, 17] };
        for stop in stops {
            assert_eq!(press("right", cx), (stop, stop));
        }
        press("shift-left", cx);
        assert_eq!(
            cx.update(|_, cx| field.read(cx).selection()),
            12..17,
            "Shift selects the word"
        );
        press("backspace", cx);
        assert_eq!(text(&field, cx), "one, два ");
        press("backspace", cx);
        assert_eq!(text(&field, cx), "one, ");
        cx.simulate_keystrokes("home");
        press("delete", cx);
        assert_eq!(text(&field, cx), if mac { ", " } else { "" });

        // In a right-to-left line the left arrow goes forward. Bytes: 0..8, 9..17.
        fill("שלום עולם", cx);
        cx.simulate_keystrokes("home");
        let stop = if mac { 8 } else { 9 };
        assert_eq!(press("left", cx), (stop, stop));
        assert_eq!(press("left", cx), (17, 17));
        assert_eq!(press("right", cx), (9, 9));
        assert_eq!(press("right", cx), (0, 0));
        press("delete", cx);
        assert_eq!(text(&field, cx), if mac { " עולם" } else { "עולם" });

        // Hebrew words inside a left-to-right line. Bytes: "ab" 0..2, "שלום" 3..11, "עולם" 12..20,
        // "cd" 21..23. On screen the second Hebrew word stands left of the first.
        fill("ab שלום עולם cd", cx);
        cx.simulate_keystrokes("home");
        let right: &[usize] = if mac {
            &[2, 12, 3, 23]
        } else {
            &[3, 12, 3, 21, 23]
        };
        for stop in right {
            assert_eq!(press("right", cx).1, *stop, "right to {stop}");
        }
        let left: &[usize] = if mac {
            &[21, 3, 11, 20, 0]
        } else {
            &[21, 3, 12, 20, 0]
        };
        for stop in left {
            assert_eq!(press("left", cx).1, *stop, "left to {stop}");
        }

        // Shift keeps the start of the selection, also inside the other direction.
        cx.simulate_keystrokes("home");
        press("right", cx);
        let anchor = right[0];
        assert_eq!(press("shift-right", cx), (anchor, 12));
        assert_eq!(press("shift-right", cx), (anchor, 3));

        // A step crosses the end of a line.
        fill("one\ntwo", cx);
        cx.simulate_keystrokes("end");
        assert_eq!(press("right", cx).1, if mac { 7 } else { 4 });
        cx.simulate_keystrokes("home");
        assert_eq!(press("left", cx).1, 0);

        // Two lines of opposite directions without a word lead into each other. The step ends
        // before it comes to a place again.
        for (lines, name, stop) in [("-\n؟", "right", 2), ("؟\n-", "left", 3)] {
            for (name, anchor) in [(name.to_owned(), stop), (format!("shift-{name}"), 0)] {
                fill(lines, cx);
                cx.update(|window, cx| {
                    field.update(cx, |field, cx| {
                        field.set_caret(0, Affinity::Downstream, false, window, cx);
                    });
                });
                assert_eq!(press(&name, cx), (anchor, stop), "{lines:?} {name}");
            }
        }
    }

    #[gpui::test]
    fn a_word_step_right_after_a_change_uses_the_changed_text(cx: &mut TestAppContext) {
        cx.update(install);
        let (field, cx) = cx.add_window_view(|_, cx| Field::note("", "Text".into(), cx));
        cx.update(|window, cx| {
            window.focus(&field.focus_handle(cx), cx);
            field.update(cx, |field, cx| {
                field.set_text("a long selection", window, cx);
            });
        });
        cx.run_until_parked();
        // All in one update: nothing is painted between the change and the step.
        cx.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("one two".into()));
            field.update(cx, |field, cx| {
                field.select_all(&SelectAll, window, cx);
                field.paste_from_clipboard(window, cx);
                assert_eq!(field.text, "one two");
                field.by_word(true, false, window, cx);
                assert_eq!(field.caret(), (7, 7));
                field.by_word(false, false, window, cx);
                assert_eq!(field.caret(), (4, 4));
                field.replace_and_mark_text_in_range(Some(0..7), "語", None, window, cx);
                field.by_word(true, false, window, cx);
                assert_eq!(field.caret(), (3, 3));
            });
        });
    }

    #[gpui::test]
    fn pasting_clipboard_with_text_and_image_inserts_text_into_field(cx: &mut TestAppContext) {
        use gpui::{ClipboardEntry, ClipboardString, Image, ImageFormat};

        cx.update(install);
        let (field, cx) = cx.add_window_view(|_, cx| Field::note("", "Text".into(), cx));
        cx.update(|window, cx| {
            window.focus(&field.focus_handle(cx), cx);
            cx.write_to_clipboard(ClipboardItem {
                entries: vec![
                    ClipboardEntry::String(ClipboardString::new(
                        "https://example.com/figure.png".into(),
                    )),
                    ClipboardEntry::Image(Image::from_bytes(ImageFormat::Png, vec![1, 2, 3, 4])),
                ],
            });
            field.update(cx, |field, cx| {
                field.paste_from_clipboard(window, cx);
                assert_eq!(field.text, "https://example.com/figure.png");
            });
        });
    }

    #[gpui::test]
    fn the_word_keys_tell_nothing_about_hidden_text(cx: &mut TestAppContext) {
        let (field, cx) = cx.add_window_view(|_, cx| Field::password("Password".to_owned(), cx));
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_text_in_range(None, "two words", window, cx);
                assert_eq!(field.word_step(9, false), 0);
                assert_eq!(field.word_step(0, true), 9);
            });
        });
    }

    #[gpui::test]
    fn only_a_pdf_password_has_the_formats_length_limit(cx: &mut TestAppContext) {
        let long = "x".repeat(crate::pilot_edit::MAX_PASSWORD_BYTES + 1);
        for (pdf, kept) in [(true, 0), (false, long.len())] {
            let (field, cx) = cx.add_window_view(|_, cx| {
                if pdf {
                    return Field::password("Password".to_owned(), cx);
                }
                let mut field = Field::inline_search("", "Value".to_owned(), cx);
                field.set_masked(true, cx);
                field
            });
            cx.update(|window, cx| {
                field.update(cx, |f, cx| {
                    f.replace_text_in_range(None, &long, window, cx);
                    assert_eq!(f.text().len(), kept);
                    assert_eq!(f.password_too_long(), pdf);
                });
            });
        }
    }

    #[gpui::test]
    fn double_and_triple_click_select_word_line_and_all_in_single_line(cx: &mut TestAppContext) {
        // 1. One-line search field: double-click selects clicked word, triple-click selects all.
        let (single, visual) = cx.add_window_view(|_, cx| {
            Field::inline_search("hello привет world", "Search".to_owned(), cx)
        });
        let (word_pos, second_word_pos) = visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            let f = single.read(cx);
            let bounds = f.bounds.expect("field painted");
            let layout = f.layout.as_ref().expect("field laid out");
            let (line0, x1) = layout.caret(2, Affinity::Downstream);
            let (line1, x2) = layout.caret(8, Affinity::Downstream);
            (
                point(
                    bounds.left() + px(x1),
                    bounds.top() + px((line0 as f32 + 0.5) * f.line_height),
                ),
                point(
                    bounds.left() + px(x2),
                    bounds.top() + px((line1 as f32 + 0.5) * f.line_height),
                ),
            )
        });

        let click = |pos: Point<Pixels>, click_count: usize| MouseDownEvent {
            button: MouseButton::Left,
            position: pos,
            modifiers: gpui::Modifiers::default(),
            click_count,
            first_mouse: false,
        };

        visual.update(|window, cx| {
            single.update(cx, |f, cx| f.on_mouse_down(&click(word_pos, 2), window, cx));
            let f = single.read(cx);
            assert_eq!(&f.text[f.selection()], "hello");

            single.update(cx, |f, cx| {
                f.on_mouse_down(&click(second_word_pos, 2), window, cx)
            });
            let f = single.read(cx);
            assert_eq!(&f.text[f.selection()], "привет");

            single.update(cx, |f, cx| f.on_mouse_down(&click(word_pos, 3), window, cx));
            let f = single.read(cx);
            assert_eq!(&f.text[f.selection()], "hello привет world");
        });

        // 2. Multiline note field: double-click selects word, triple-click selects that line only.
        let (multi, visual_m) = cx.add_window_view(|_, cx| {
            Field::note("alpha beta\ngamma delta\nepsilon", "Note".to_owned(), cx)
        });
        let line2_pos = visual_m.update(|window, cx| {
            window.draw(cx).clear(cx);
            let f = multi.read(cx);
            let bounds = f.bounds.expect("note painted");
            let layout = f.layout.as_ref().expect("note laid out");
            let gamma_offset = "alpha beta\ngam".len();
            let (line, x) = layout.caret(gamma_offset, Affinity::Downstream);
            point(
                bounds.left() + px(x),
                bounds.top() + px((line as f32 + 0.5) * f.line_height),
            )
        });

        visual_m.update(|window, cx| {
            multi.update(cx, |f, cx| {
                f.on_mouse_down(&click(line2_pos, 2), window, cx)
            });
            let f = multi.read(cx);
            assert_eq!(&f.text[f.selection()], "gamma");

            multi.update(cx, |f, cx| {
                f.on_mouse_down(&click(line2_pos, 3), window, cx)
            });
            let f = multi.read(cx);
            assert_eq!(&f.text[f.selection()], "gamma delta");
        });
    }

    #[gpui::test]
    fn deleting_a_double_clicked_word_ends_the_held_drag(cx: &mut TestAppContext) {
        let (field, visual) =
            cx.add_window_view(|_, cx| Field::inline_search("🙂 привет", "Search".to_owned(), cx));
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            cx.write_to_clipboard(ClipboardItem::new_string("previous copy".to_owned()));
            let f = field.read(cx);
            let bounds = f.bounds.expect("field painted");
            let (_, x) = f
                .layout
                .as_ref()
                .unwrap()
                .caret("🙂 пр".len(), Affinity::Downstream);
            let y = bounds.top() + px(f.line_height / 2.0);
            field.update(cx, |f, cx| {
                f.on_mouse_down(
                    &MouseDownEvent {
                        button: MouseButton::Left,
                        position: point(bounds.left() + px(x), y),
                        modifiers: gpui::Modifiers::none(),
                        click_count: 2,
                        first_mouse: false,
                    },
                    window,
                    cx,
                );
                assert_eq!(&f.text[f.selection()], "привет");
                f.backspace(&Backspace, window, cx);
            });

            window.draw(cx).clear(cx);
            field.update(cx, |f, cx| {
                f.on_mouse_move(
                    &MouseMoveEvent {
                        position: point(bounds.left(), y),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: gpui::Modifiers::none(),
                    },
                    window,
                    cx,
                );
                f.copy(&Copy, window, cx);
                assert_eq!(f.text(), "🙂 ");
            });
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("previous copy")
            );
        });
    }

    #[gpui::test]
    fn clicking_before_repaint_cannot_select_from_deleted_text(cx: &mut TestAppContext) {
        let (field, visual) =
            cx.add_window_view(|_, cx| Field::inline_search("привет🙂", "Search".to_owned(), cx));
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            field.update(cx, |f, cx| {
                let bounds = f.bounds.expect("field painted");
                let position = point(bounds.right(), bounds.top() + px(f.line_height / 2.0));
                f.select_everything(window, cx);
                f.backspace(&Backspace, window, cx);
                f.on_mouse_down(
                    &MouseDownEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers: gpui::Modifiers::none(),
                        click_count: 1,
                        first_mouse: false,
                    },
                    window,
                    cx,
                );
                assert_eq!(f.text(), "");
                assert_eq!(f.selection(), 0..0);
            });
        });
    }

    #[gpui::test]
    fn pasting_multiline_text_into_single_line_field_replaces_line_breaks_with_spaces(
        cx: &mut TestAppContext,
    ) {
        let payload = "alpha\r\nbeta\ngamma\rdelta";

        // Single-line fields (Search, Prefix, Page) turn line breaks into spaces.
        let (search, v1) =
            cx.add_window_view(|_, cx| Field::inline_search("", "Search".to_owned(), cx));
        v1.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(payload.to_owned()));
            search.update(cx, |f, cx| f.paste(&Paste, window, cx));
            assert_eq!(search.read(cx).text(), "alpha beta gamma delta");
        });

        let (prefix, v2) = cx.add_window_view(|_, cx| Field::prefix("Prefix".to_owned(), cx));
        v2.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("sec\n1".to_owned()));
            prefix.update(cx, |f, cx| f.paste(&Paste, window, cx));
            assert_eq!(prefix.read(cx).text(), "sec 1");
        });

        // Multiline note field preserves line breaks as `\n`.
        let (note, v3) = cx.add_window_view(|_, cx| Field::note("", "Note".to_owned(), cx));
        v3.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(payload.to_owned()));
            note.update(cx, |f, cx| f.paste(&Paste, window, cx));
            assert_eq!(note.read(cx).text(), "alpha\nbeta\ngamma\ndelta");
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn linux_middle_click_pastes_primary_at_click_position_and_stops_propagation(
        cx: &mut TestAppContext,
    ) {
        struct MiddleHost {
            field: Entity<Field>,
            outer_middle_clicks: usize,
        }

        impl Render for MiddleHost {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .w(px(300.))
                    .h(px(120.))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(|host, _, _, _| {
                            host.outer_middle_clicks += 1;
                        }),
                    )
                    .child(self.field.clone())
            }
        }

        // Single-line Search field: middle-click pastes PRIMARY with newlines
        // flattened to spaces, inserts at the clicked position without
        // overwriting an existing selection, and does not bubble to outer pan.
        let (host, visual) = cx.add_window_view(|_, cx| MiddleHost {
            field: cx.new(|cx| Field::inline_search("hello world", "Search".to_owned(), cx)),
            outer_middle_clicks: 0,
        });
        let field = visual.update(|_, cx| host.read(cx).field.clone());
        let insert_pos = visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            // Select "hello" first to verify middle-click inserts at click
            // position rather than wiping the selection.
            field.update(cx, |f, cx| {
                f.anchor = 0;
                f.set_caret(5, Affinity::Downstream, true, window, cx);
            });
            cx.write_to_primary(ClipboardItem::new_string("dear\nfriend".to_owned()));
            let f = field.read(cx);
            let bounds = f.bounds.expect("field painted");
            let layout = f.layout.as_ref().expect("field laid out");
            let (line, x) = layout.caret(6, Affinity::Downstream);
            point(
                bounds.left() + px(x),
                bounds.top() + px((line as f32 + 0.5) * f.line_height),
            )
        });
        visual.simulate_mouse_down(insert_pos, MouseButton::Middle, gpui::Modifiers::none());
        visual.simulate_mouse_up(insert_pos, MouseButton::Middle, gpui::Modifiers::none());
        visual.update(|_, cx| {
            assert_eq!(field.read(cx).text(), "hello dear friendworld");
            assert_eq!(
                host.read(cx).outer_middle_clicks,
                0,
                "middle-click inside text field must not bubble to outer handlers"
            );
        });

        // Multiline Note field preserves line breaks from PRIMARY.
        let (note, visual_note) =
            cx.add_window_view(|_, cx| Field::note("top ", "Note".to_owned(), cx));
        let note_pos = visual_note.update(|window, cx| {
            window.draw(cx).clear(cx);
            cx.write_to_primary(ClipboardItem::new_string("line1\r\nline2".to_owned()));
            let f = note.read(cx);
            let bounds = f.bounds.expect("note painted");
            point(bounds.right() - px(4.), bounds.top() + px(4.))
        });
        visual_note.simulate_mouse_down(note_pos, MouseButton::Middle, gpui::Modifiers::none());
        visual_note.simulate_mouse_up(note_pos, MouseButton::Middle, gpui::Modifiers::none());
        visual_note.update(|_, cx| {
            assert_eq!(note.read(cx).text(), "top line1\nline2");
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn linux_user_selection_updates_primary_without_clobbering_on_programmatic_select(
        cx: &mut TestAppContext,
    ) {
        cx.update(install);
        let (field, visual) = cx.add_window_view(|_, cx| {
            Field::inline_search("alpha beta gamma", "Search".to_owned(), cx)
        });
        let (alpha_pos, beta_start, beta_end) = visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            cx.write_to_primary(ClipboardItem::new_string("from-other-app".to_owned()));
            // Programmatic auto-select (as Ctrl+F / inline page focus do) must
            // leave the user's PRIMARY selection intact.
            field.update(cx, |f, cx| f.select_everything(window, cx));
            assert_eq!(
                cx.read_from_primary().and_then(|item| item.text()),
                Some("from-other-app".to_owned())
            );
            field.update(cx, |f, cx| f.select_all_text(window, cx));
            assert_eq!(
                cx.read_from_primary().and_then(|item| item.text()),
                Some("from-other-app".to_owned())
            );

            let f = field.read(cx);
            let bounds = f.bounds.expect("field painted");
            let layout = f.layout.as_ref().expect("field laid out");
            let at = |offset| {
                let (line, x) = layout.caret(offset, Affinity::Downstream);
                point(
                    bounds.left() + px(x),
                    bounds.top() + px((line as f32 + 0.5) * f.line_height),
                )
            };
            (at(2), at(6), at(10))
        });

        // Double-click selects word and writes PRIMARY.
        visual.simulate_mouse_down(alpha_pos, MouseButton::Left, gpui::Modifiers::none());
        visual.simulate_mouse_up(alpha_pos, MouseButton::Left, gpui::Modifiers::none());
        visual.update(|window, cx| {
            field.update(cx, |f, cx| {
                f.on_mouse_down(
                    &MouseDownEvent {
                        button: MouseButton::Left,
                        position: alpha_pos,
                        modifiers: gpui::Modifiers::default(),
                        click_count: 2,
                        first_mouse: false,
                    },
                    window,
                    cx,
                );
            });
            assert_eq!(
                cx.read_from_primary().and_then(|item| item.text()),
                Some("alpha".to_owned())
            );
        });

        // Mouse drag selection updates PRIMARY on release; collapsing selection
        // with a plain click leaves PRIMARY intact.
        visual.simulate_mouse_down(beta_start, MouseButton::Left, gpui::Modifiers::none());
        visual.simulate_mouse_move(beta_end, MouseButton::Left, gpui::Modifiers::none());
        visual.simulate_mouse_up(beta_end, MouseButton::Left, gpui::Modifiers::none());
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_primary().and_then(|item| item.text()),
                Some("beta".to_owned())
            );
        });

        visual.simulate_mouse_down(alpha_pos, MouseButton::Left, gpui::Modifiers::none());
        visual.simulate_mouse_up(alpha_pos, MouseButton::Left, gpui::Modifiers::none());
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_primary().and_then(|item| item.text()),
                Some("beta".to_owned()),
                "collapsing selection must not clear PRIMARY"
            );
        });

        // Explicit keyboard selection (Ctrl+A) writes PRIMARY.
        visual.simulate_keystrokes("ctrl-a");
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_primary().and_then(|item| item.text()),
                Some("alpha beta gamma".to_owned())
            );
        });
    }

    #[cfg(not(target_os = "linux"))]
    #[gpui::test]
    fn non_linux_middle_click_does_not_paste_into_field(cx: &mut TestAppContext) {
        let (field, visual) =
            cx.add_window_view(|_, cx| Field::inline_search("keep", "Search".to_owned(), cx));
        let pos = visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            cx.write_to_clipboard(ClipboardItem::new_string("ignored".to_owned()));
            field.read(cx).bounds.expect("field painted").center()
        });
        visual.simulate_mouse_down(pos, MouseButton::Middle, gpui::Modifiers::none());
        visual.simulate_mouse_up(pos, MouseButton::Middle, gpui::Modifiers::none());
        visual.update(|_, cx| {
            assert_eq!(field.read(cx).text(), "keep");
        });
    }
}
