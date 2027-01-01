//! One-based physical pages for offline output, printing, DjVu conversion, and DOCX export.
//! A printed page label is never a page index.
use super::super::export::{PrintProbe, PrintQueues};
use super::{Action, Command, Dialog, Panel, Targets, Viewer};
use crate::shell::status::{Message as _, Voice};
use crate::ui::{Access, Button, ButtonLook, Press};
use crate::ui::{ControlStates as _, TooltipExt as _};
use crate::{
    field::{self, Field},
    jobs::Stop,
    layout::ViewMode,
    ocr::chooser,
    output::{
        Conversion, Direction, Export, Format, Orientation, Paper, PdfLayout, Print,
        djvu_convert::{self, DjvuConvertInfo, PageMetric, SizeEstimate, SourceEstimate},
    },
    page_range,
    pilot_edit::PageOp,
    shell::{catalog::Strings, settings::Settings, theme::Theme},
    ui::{
        self, Badge, BadgeSize, BadgeTone, BadgeVariant, CaretSide, Checkbox, CheckboxSize,
        Disclosure, Kept, RadioCard, RadioCardGroup, RadioCardVariant, Select, SelectChanged,
        SelectOption, tokens,
    },
};
use evb_ui::Look;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, Focusable, FontWeight, KeyDownEvent, Role,
    SharedString, Window, div, prelude::*, px,
};
use std::collections::BTreeSet;

/// Translates a DjVu metadata-read error through the file-open error owner so damaged or
/// unreadable files never say "DjVu conversion failed" before conversion even starts.
fn djvu_info_error_message(
    error: &crate::engine::Error,
    path: Option<&std::path::Path>,
    strings: &Strings,
) -> String {
    let djvu_path = path
        .filter(|path| crate::djvu::is_djvu(path))
        .unwrap_or_else(|| std::path::Path::new("document.djvu"));
    let code = crate::shell::catalog::file_code(error);
    let key = crate::application::open_error_key(code, Some(djvu_path));
    let text = strings.text(key);
    if !text.contains("{name}") {
        return text.to_owned();
    }
    match path
        .and_then(std::path::Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
    {
        Some(name) => crate::ocr::session::fill(text, &[("name", name)]),
        None => strings.text("errors.file.open").to_owned(),
    }
}

/// Materialization cap matching Stable `PRINT_PAGE_RANGE_MATERIALIZATION_LIMIT`.
const MAX_MATERIALIZED_PAGES: usize = 100_000;

#[cfg(test)]
type InfoLoaderFn =
    Box<dyn FnMut() -> Result<DjvuConvertInfo, crate::engine::Error> + Send + 'static>;
#[cfg(test)]
type EstimateLoaderFn = Box<
    dyn FnMut(&DjvuConvertInfo) -> Result<Vec<SizeEstimate>, crate::engine::Error> + Send + 'static,
>;

#[cfg(test)]
#[derive(Default)]
struct TestDjvuHooks {
    info_loader: Option<InfoLoaderFn>,
    estimate_loader: Option<EstimateLoaderFn>,
}

#[cfg(test)]
static TEST_DJVU_HOOKS: std::sync::Mutex<Option<TestDjvuHooks>> = std::sync::Mutex::new(None);
#[cfg(test)]
static TEST_DJVU_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

static PRINT_PROBE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[cfg(test)]
type TestPrintQueuesProbe = std::sync::Arc<
    dyn Fn(Stop, gpui::BackgroundExecutor) -> gpui::Task<Result<Vec<String>, crate::engine::Error>>
        + Send
        + Sync,
>;

#[cfg(test)]
static TEST_PRINT_QUEUES_PROBE: std::sync::Mutex<Option<TestPrintQueuesProbe>> =
    std::sync::Mutex::new(None);
#[cfg(test)]
static TEST_PRINT_QUEUES_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn page_metrics_from_boxes(pages: &[crate::layout::PageBox]) -> Option<Vec<PageMetric>> {
    let metrics: Vec<PageMetric> = pages
        .iter()
        .map(|page| {
            let w = page.view_box[2];
            let h = page.view_box[3];
            if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
                return None;
            }
            let dpi = if page.user_unit.is_finite() && page.user_unit > 0.0 {
                (72.0 / page.user_unit).round() as u32
            } else {
                0
            };
            Some(PageMetric {
                width: w.trunc() as u32,
                height: h.trunc() as u32,
                dpi,
            })
        })
        .collect::<Option<_>>()?;
    (!metrics.is_empty()).then_some(metrics)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Row {
    Close,
    All,
    Current,
    Selected,
    Range,
    Format,
    Layout,
    Orientation,
    Scale,
    Paper,
    Order,
    FirstSingle,
    Marks,
    Attachments,
    Metadata,
    Previous,
    Next,
    Retry,
    PrintLayout,
    Conversion,
    AdvancedRaster,
    Bookmarks,
    /// Split's way to Clean up scan, which finds the fold on every page of an uneven scan.
    CleanUpScan,
    Apply,
    Cancel,
}

impl Row {
    fn cycles(self) -> bool {
        matches!(
            self,
            Self::Format
                | Self::Conversion
                | Self::Layout
                | Self::Orientation
                | Self::Scale
                | Self::Paper
                | Self::Order
                | Self::Marks
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Docx,
    ExportPdf,
    File(Format),
    Print(Print),
    /// The open document, in place.
    Split,
}

#[derive(Clone, Copy, PartialEq)]
enum Setting {
    Layout(ViewMode),
    Order(Direction),
    Size(Paper),
    Turn(Orientation),
    Marks(bool),
    Format(Format),
}

const LAYOUTS: [ViewMode; 3] = [
    ViewMode::Single,
    ViewMode::Facing,
    ViewMode::FacingFirstSingle,
];

const ORIENTATIONS: [Orientation; 3] = [
    Orientation::Auto,
    Orientation::Portrait,
    Orientation::Landscape,
];

/// Whether a page keeps its size on paper, and the choice's name.
const SCALES: [(bool, &str); 2] = [
    (false, "optimizePdf.preview.fit"),
    (true, "zoom.actualSize"),
];

struct PdfSelect {
    row: Row,
    field: Entity<Select<Setting>>,
    _sub: gpui::Subscription,
}
impl PdfSelect {
    fn new(row: Row, stacked: bool, target: Target, cx: &mut Context<Viewer>) -> Self {
        let s = &cx.global::<Settings>().active.strings;
        let option = |setting, key| SelectOption::new(setting, s.text(key).to_owned());
        let options = match row {
            Row::Layout => LAYOUTS
                .map(|v| option(Setting::Layout(v), layout_key(v)))
                .to_vec(),
            Row::Order => [
                (Direction::Ltr, "scanCleanup.layout.leftToRight"),
                (Direction::Rtl, "scanCleanup.layout.rightToLeft"),
                (Direction::Ttb, "print.topToBottom"),
            ]
            .into_iter()
            .take(if stacked { 3 } else { 2 })
            .map(|(v, key)| option(Setting::Order(v), key))
            .collect(),
            Row::Paper => Paper::ALL
                .map(|v| {
                    SelectOption::new(
                        Setting::Size(v),
                        match v {
                            Paper::Original => s.text("print.ownSize"),
                            Paper::A4 => "A4",
                            Paper::A3 => "A3",
                            Paper::Letter => s.text("equalizeSizes.targetLetter"),
                            Paper::Tabloid => "Tabloid",
                        }
                        .to_owned(),
                    )
                })
                .to_vec(),
            Row::Orientation => ORIENTATIONS
                .map(|v| option(Setting::Turn(v), orientation_key(v)))
                .to_vec(),
            Row::Marks => vec![
                option(Setting::Marks(false), "print.editable"),
                option(Setting::Marks(true), "print.printable"),
            ],
            Row::Format => [
                (Format::Png, "PNG"),
                (Format::Jpeg, "JPEG"),
                (Format::Tiff, "TIFF"),
            ]
            .map(|(v, label)| SelectOption::new(Setting::Format(v), label))
            .to_vec(),
            _ => unreachable!(),
        };
        let initial = match (row, target) {
            (Row::Format, Target::File(format)) => Some(Setting::Format(format)),
            _ => None,
        };
        let field = Select::new(options, initial, cx);
        let sub = cx.subscribe(&field, move |v, _, event: &SelectChanged<Setting>, cx| {
            let Some(Dialog {
                panel: Panel::Output(d),
                selected,
                ..
            }) = &mut v.controls.dialog
            else {
                return;
            };
            match event.0 {
                Setting::Layout(mode) => d.layout.print.layout = mode,
                Setting::Order(direction) => d.layout.direction = direction,
                Setting::Size(paper) => d.layout.paper = paper,
                Setting::Turn(turn) => d.layout.print.orientation = turn,
                Setting::Marks(marks) => d.layout.marks = marks,
                Setting::Format(format) => d.target = Target::File(format),
            }
            if let Some(index) = d.rows().iter().position(|r| *r == row) {
                *selected = index;
            }
            v.refresh_pdf(false, cx);
            cx.notify();
        });
        Self {
            row,
            field,
            _sub: sub,
        }
    }
    fn sync(&self, target: Target, l: PdfLayout, cx: &mut App) {
        let value = match self.row {
            Row::Layout => Setting::Layout(l.print.layout),
            Row::Order => Setting::Order(l.direction),
            Row::Paper => Setting::Size(l.paper),
            Row::Orientation => Setting::Turn(l.print.orientation),
            Row::Marks => Setting::Marks(l.imposed() || l.marks),
            Row::Format => {
                let Target::File(format) = target else {
                    return;
                };
                Setting::Format(format)
            }
            _ => unreachable!(),
        };
        self.field
            .update(cx, |f, cx| f.set_selected(Some(value), cx));
    }
}

pub(super) type PdfRevision = (u64, u64, Option<u64>);
type Revision = Option<PdfRevision>;
#[derive(Clone, PartialEq, Eq)]
struct PdfRequest {
    revision: Revision,
    export: Export,
    layout: crate::output::PdfLayout,
    sheet: u32,
}
type Preview = Result<
    (
        u32,
        Vec<u32>,
        [f64; 2],
        Option<std::sync::Arc<gpui::RenderImage>>,
    ),
    &'static str,
>;
pub(super) struct OutputDialog {
    selects: Vec<PdfSelect>,
    /// Each page's width and height as shown, for Split.
    sizes: Vec<(f64, f64)>,
    extras: (bool, bool),
    layout: crate::output::PdfLayout,
    sheet: u32,
    picture: Kept<PdfRequest, Preview>,
    frozen: (Revision, crate::output::PreviewSource),
    target: Target,
    scope: Row,
    total: u32,
    current: u32,
    /// The current page as the choice and summary name it.
    current_caption: String,
    selection: Vec<u32>,
    /// The generation of the bytes the pages above were chosen on (T3).
    generation: u64,
    field: Entity<Field>,
    conversion: Conversion,
    advanced_open: bool,
    bookmarks: bool,
    has_bookmarks: bool,
    file_name: String,
    /// Fallback page metrics from the currently open DjVu view before async metadata finishes.
    fallback_page_metrics: Option<Vec<PageMetric>>,
    fallback_source_dpi: Option<u32>,
    djvu_info: Kept<u64, Result<DjvuConvertInfo, String>>,
    djvu_info_gen: u64,
    djvu_estimates: Kept<u64, Vec<SizeEstimate>>,
    _range_change: gpui::Subscription,
    _range_focus: gpui::Subscription,
    _range_blur: gpui::Subscription,
    range_touched: bool,
    /// Single availability decision from `print::queues`: `Probe` when no
    /// dialog probe runs (non-Linux), `Pending` while Linux probes in flight,
    /// and `Decided([])` / `Decided(queues)` once decided.
    print_queues: PrintQueues,
}

/// Parses a typed comma list of [`page_range::span`]s:
/// - deduplicates and sorts ascending within `1..=total`
/// - returns `None` for empty input, out-of-bounds, malformed syntax, or >100,000 pages
pub(crate) fn typed_pages(text: &str, total: u32) -> Option<Vec<u32>> {
    let mut pages = BTreeSet::new();
    for part in text
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let (start, end) = page_range::span(part, total)?;
        let span = (end - start) as usize + 1;
        if pages.len().saturating_add(span) > MAX_MATERIALIZED_PAGES {
            return None;
        }
        for page in start..=end {
            pages.insert(page);
        }
    }
    (!pages.is_empty()).then(|| pages.into_iter().collect())
}

fn layout_key(mode: ViewMode) -> &'static str {
    match mode {
        ViewMode::Single => "print.layoutSingle",
        ViewMode::Facing => "print.layoutFacing",
        ViewMode::FacingFirstSingle => "print.layoutFacingFirstSingle",
    }
}

fn dpi_label(s: &Strings, (min, max): (u32, u32), sub: u32) -> String {
    let dpi = |v| s.format_uint(u64::from(djvu_convert::resulting_dpi(v, sub)));
    let (low, high) = (dpi(min), dpi(max));
    let label = if low == high {
        low
    } else {
        format!("{low}–{high}")
    };
    format!("{label} {}", s.text("common.unitDpi"))
}

fn orientation_key(orientation: Orientation) -> &'static str {
    match orientation {
        Orientation::Auto => "settings.uiScaleAuto",
        Orientation::Portrait => "print.orientationPortrait",
        Orientation::Landscape => "print.orientationLandscape",
    }
}

/// Formats Stable's `print.summary` for the selected page count, layout, and orientation (§7).
pub(crate) fn print_summary(s: &Strings, print: Print, selected_pages: usize) -> String {
    let layout = s.text(layout_key(print.layout));
    let orientation = s.text(orientation_key(print.orientation));
    s.count("print.summary", selected_pages)
        .replace("{layout}", layout)
        .replace("{orientation}", orientation)
}

impl OutputDialog {
    fn sheets(&self) -> u32 {
        self.picture
            .wanted_key()
            .or_else(|| self.picture.shown_key())
            .map_or(1, |k| k.layout.groups(k.export.pages.len()).len as u32)
    }
    fn request(&self, revision: Revision, pages: Vec<u32>) -> PdfRequest {
        PdfRequest {
            revision,
            layout: self.layout,
            sheet: self.sheet,
            export: Export {
                pages,
                format: Format::Pdf,
                conversion: self.conversion,
                bookmarks: false,
            },
        }
    }

    fn accepts(&self, key: &PdfRequest) -> bool {
        key.revision.is_some_and(|(_, n, _)| n == self.generation)
            && self
                .picture
                .wanted_key()
                .or_else(|| self.picture.shown_key())
                == Some(key)
            && matches!(
                self.picture.current(),
                None | Some(Ok(_) | Err("print.previewFailed"))
            )
    }

    fn retry_preview(&self) -> bool {
        matches!(self.picture.current(), Some(Err(_) | Ok((_, _, _, None))))
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::Close];
        if matches!(self.target, Target::File(Format::Pdf)) {
            if self.djvu_info_error().is_some() {
                rows.push(Row::Retry);
            }
            rows.extend([Row::Conversion, Row::AdvancedRaster]);
        }
        rows.push(Row::All);
        if !self.layout.combine {
            rows.push(Row::Current);
        }
        if !self.selection.is_empty() {
            rows.push(Row::Selected);
        }
        rows.push(Row::Range);
        match self.target {
            Target::ExportPdf if self.layout.combine => {
                rows.extend([Row::Order, Row::FirstSingle]);
                if self.retry_preview() {
                    rows.push(Row::Retry);
                }
                rows.extend([Row::Previous, Row::Next]);
            }
            Target::ExportPdf => {
                rows.push(Row::Layout);
                if self.layout.print.layout != ViewMode::Single {
                    rows.push(Row::Order)
                }
                rows.push(Row::Paper);
                if self.layout.paper != Paper::Original {
                    rows.push(Row::Orientation)
                }
                if !self.layout.imposed() {
                    rows.push(Row::Marks);
                    if !self.layout.marks {
                        if self.extras.0 {
                            rows.push(Row::Attachments);
                        }
                        if self.extras.1 {
                            rows.push(Row::Metadata);
                        }
                    }
                }
                if self.retry_preview() {
                    rows.push(Row::Retry);
                }
                rows.extend([Row::Previous, Row::Next, Row::PrintLayout]);
            }
            Target::Split => rows.extend([Row::Order, Row::CleanUpScan]),
            Target::File(Format::Pdf) => rows.push(Row::Bookmarks),
            Target::Docx | Target::File(Format::MultipageTiff) => {}
            Target::Print(print) => {
                rows.extend([Row::Layout, Row::Orientation]);
                if self.offers_scale(print) {
                    rows.push(Row::Scale);
                }
            }
            Target::File(Format::Png | Format::Jpeg | Format::Tiff) => rows.push(Row::Format),
        }
        rows.extend([Row::Cancel, Row::Apply]);
        rows
    }

    pub(super) fn ids(&self) -> Vec<String> {
        self.rows().into_iter().map(|r| format!("{r:?}")).collect()
    }

    fn title(&self) -> &'static str {
        match self.target {
            Target::Docx => "toolbar.exportDocx",
            Target::ExportPdf if self.layout.combine => "menu.combineTwoPages",
            Target::Split => "menu.splitPages",
            Target::ExportPdf => "print.exportPdf",
            Target::File(Format::Pdf) => "djvu.convertDialog.title",
            Target::File(Format::MultipageTiff) => "dialogs.exportMultiPageTiff",
            Target::Print(_) => "toolbar.print",
            Target::File(_) => "dialogs.exportImages",
        }
    }

    fn caption(&self, row: Row, s: &Strings) -> String {
        match row {
            Row::Close => s.text("common.close").to_owned(),
            Row::All => s
                .text("print.scopeAll")
                .replace("{count}", &s.format_uint(u64::from(self.total))),
            Row::Current => s
                .text("print.scopeCurrent")
                .replace("{page}", &self.current_caption),
            Row::Selected => s
                .text("print.scopeSelected")
                .replace("{count}", &s.format_uint(self.selection.len() as u64)),
            Row::Range => s.text("print.scopeRange").to_owned(),
            Row::Format => match self.target {
                Target::File(Format::Png) => "PNG",
                Target::File(Format::Jpeg) => "JPEG",
                _ => "TIFF",
            }
            .to_owned(),
            Row::Layout => s.text("zoom.sectionLayout").to_owned(),
            Row::Orientation => s.text("print.orientationLabel").to_owned(),
            Row::Scale => s.text("print.scaleLabel").to_owned(),
            Row::Order => s.text("scanCleanup.layout.readingOrder").to_owned(),
            Row::FirstSingle => s.text("print.firstPageSingle").to_owned(),
            Row::Paper => s.text("print.size").to_owned(),
            Row::Attachments => s.text("pageOps.extractOmitAttachments").to_owned(),
            Row::Metadata => s.text("pageOps.extractOmitMetadata").to_owned(),
            Row::Marks => s.text("print.marks").to_owned(),
            Row::Previous => s.text("pageDropdown.previousPage").to_owned(),
            Row::Retry if self.target == Target::File(Format::Pdf) => {
                s.text("common.retry").to_owned()
            }
            Row::Retry => s.text("print.tryPreview").to_owned(),
            Row::Next => s.text("pageDropdown.nextPage").to_owned(),
            Row::PrintLayout => s.text("print.printLayout").to_owned(),
            Row::Conversion => s.text(self.conversion.label()).to_owned(),
            Row::AdvancedRaster => s.text("djvu.convertDialog.advancedRaster").to_owned(),
            Row::Bookmarks => s.text("djvu.convertDialog.preserveBookmarks").to_owned(),
            Row::CleanUpScan => s.text("toolbar.cleanUpScan").to_owned(),
            Row::Apply => s
                .text(match self.target {
                    Target::Docx => "toolbar.exportDocx",
                    Target::ExportPdf => "dialogs.savePdf",
                    Target::File(Format::MultipageTiff) => "export.exportTiffAction",
                    Target::File(Format::Pdf) => "common.convert",
                    Target::Print(_) => "menu.print",
                    Target::Split => "print.split",
                    Target::File(_) => "dialogs.exportImages",
                })
                .to_owned(),
            Row::Cancel => s.text("common.cancel").to_owned(),
        }
    }

    fn pages(&self, cx: &App) -> Option<Vec<u32>> {
        match self.scope {
            Row::Current => Some(vec![self.current]),
            Row::Selected => Some(self.selection.clone()),
            // All leaves single pages, such as the cover, whole.
            Row::All if self.target == Target::Split => Some(
                (1..)
                    .zip(&self.sizes)
                    .filter(|(_, (width, height))| match self.layout.direction {
                        Direction::Ttb => height > width,
                        _ => width > height,
                    })
                    .map(|(page, _)| page)
                    .collect(),
            ),
            Row::All if self.total as usize <= MAX_MATERIALIZED_PAGES => {
                Some((1..=self.total).collect())
            }
            Row::Range => typed_pages(self.field.read(cx).text(), self.total),
            _ => None,
        }
    }

    fn conversion_ready(&self, source: Option<SourceEstimate>) -> bool {
        source.is_none_or(|source| {
            self.djvu_info.current().is_some_and(Result::is_ok)
                && djvu_convert::preset_allowed(source, self.conversion)
        })
    }

    fn scale_by_system(&self) -> bool {
        match &self.print_queues {
            PrintQueues::Decided(queues) => queues.is_empty(),
            PrintQueues::Pending(..) => true,
            PrintQueues::Probe => false,
        }
    }

    fn offers_scale(&self, print: Print) -> bool {
        !self.scale_by_system() && print.offers_actual_size()
    }

    fn print_options(
        options: Print,
        scale_by_system: bool,
        active_row: Option<Row>,
        window: &Window,
        cx: &Context<Viewer>,
    ) -> gpui::Div {
        let active = &cx.global::<Settings>().active;
        let s = &active.strings;
        let theme = Theme::new(active.dark);
        let pad = |value: f32| px(value * Look::of(cx).scale(window));
        let wide = window.viewport_size().width >= px(40. * tokens::FONT_SIZE_BASE);
        let group = |id: &'static str, key: &'static str, choices: gpui::Div| {
            let label = s.text(key).to_owned();
            div()
                .id(id)
                .role(Role::Group)
                .aria_label(SharedString::from(label.clone()))
                .flex()
                .flex_col()
                .min_w_0()
                .gap(pad(tokens::SPACE_3XL))
                .child(
                    div()
                        .text_size(pad(tokens::TEXT_SIZE_BODY))
                        .line_height(gpui::relative(tokens::LINE_HEIGHT_BODY))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.strong)
                        .child(label),
                )
                .child(choices)
        };
        let list = || div().flex().flex_col().gap(pad(tokens::SPACE_3XS));
        let mut layouts = list();
        for (index, mode) in LAYOUTS.into_iter().enumerate() {
            let entity = cx.entity();
            let selected = options.layout == mode;
            layouts = layouts.child(
                ui::ChoiceRow::new(
                    ("print-layout-option", index),
                    s.text(layout_key(mode)).to_owned(),
                    selected,
                    Press::task(true, move |_, cx| {
                        entity.update(cx, |v, cx| {
                            v.change_print(Row::Layout, |p| p.layout = mode, cx)
                        })
                    }),
                )
                .keyboard_focus(selected && active_row == Some(Row::Layout)),
            );
        }
        let mut orientations = list();
        for (index, orientation) in ORIENTATIONS.into_iter().enumerate() {
            let entity = cx.entity();
            let selected = options.orientation == orientation;
            orientations = orientations.child(
                ui::ChoiceRow::new(
                    ("print-orientation-option", index),
                    s.text(orientation_key(orientation)).to_owned(),
                    selected,
                    Press::task(true, move |_, cx| {
                        entity.update(cx, |v, cx| {
                            v.change_print(Row::Orientation, |p| p.orientation = orientation, cx)
                        })
                    }),
                )
                .keyboard_focus(selected && active_row == Some(Row::Orientation)),
            );
        }
        // Its two choices stand below the tracks of the groups above.
        let mut scales = div()
            .grid()
            .grid_cols(if wide { 3 } else { 1 })
            .gap_x(pad(tokens::SPACE_12XL))
            .gap_y(pad(tokens::SPACE_3XS));
        let offers_scale = !scale_by_system && options.offers_actual_size();
        for (index, (actual, key)) in SCALES.into_iter().enumerate() {
            let entity = cx.entity();
            let selected = !scale_by_system && options.at_actual_size() == actual;
            let choice = ui::ChoiceRow::new(
                ("print-scale-option", index),
                s.text(key).to_owned(),
                selected,
                Press::task(offers_scale, move |_, cx| {
                    entity.update(cx, |v, cx| {
                        v.change_print(Row::Scale, |p| p.actual_size = actual, cx)
                    })
                }),
            )
            .keyboard_focus(selected && active_row == Some(Row::Scale));
            scales = scales.child(
                div()
                    .min_w_0()
                    .when(wide && !actual, |el| el.col_span(2))
                    .child(choice),
            );
        }
        // PdfPrintDialog gives the longer layout names two tracks at 40rem and up.
        div()
            .grid()
            .grid_cols(if wide { 3 } else { 1 })
            .flex_none()
            .gap(pad(tokens::SPACE_12XL))
            .py(pad(tokens::SPACE_12XL))
            .border_t_1()
            .border_b_1()
            .border_color(theme.border)
            .child(
                group("print-layout-group", "zoom.sectionLayout", layouts)
                    .when(wide, |el| el.col_span(2)),
            )
            .child(group(
                "print-orientation-group",
                "print.orientationLabel",
                orientations,
            ))
            .child(
                group("print-scale-group", "print.scaleLabel", scales)
                    .when(wide, |el| el.col_span(3)),
            )
    }

    fn djvu_info_ok(&self) -> Option<&DjvuConvertInfo> {
        self.djvu_info.shown().and_then(|res| res.as_ref().ok())
    }

    fn djvu_info_error(&self) -> Option<&str> {
        self.djvu_info
            .current()
            .and_then(|res| res.as_ref().err())
            .map(String::as_str)
    }

    fn djvu_estimates_slice(&self) -> &[SizeEstimate] {
        self.djvu_estimates.shown().map_or(&[], Vec::as_slice)
    }

    fn djvu_dpi_range(&self, cx: &App) -> Option<(u32, u32)> {
        if let Some(metrics) = self
            .djvu_info_ok()
            .and_then(|info| info.page_sizes.as_deref())
            .or(self.fallback_page_metrics.as_deref())
        {
            let mut range = (u32::MAX, 0);
            for page in self.pages(cx)? {
                let dpi = metrics.get(page as usize - 1)?.dpi;
                if dpi == 0 {
                    return None;
                }
                range = (range.0.min(dpi), range.1.max(dpi));
            }
            return (range.1 > 0).then_some(range);
        }
        let dpi = self
            .djvu_info_ok()
            .map(|info| info.source_dpi)
            .or(self.fallback_source_dpi)
            .filter(|&dpi| dpi > 0)?;
        Some((dpi, dpi))
    }

    fn djvu_source(&self, selected: Option<&[u32]>) -> Option<SourceEstimate> {
        if self.target != Target::File(Format::Pdf) {
            return None;
        }
        let selected_slice = selected.filter(|p| p.len() < self.total as usize);
        Some(match self.djvu_info_ok() {
            Some(info) => djvu_convert::estimate_source(
                info.page_count,
                info.source_dpi,
                info.page_sizes.as_deref(),
                selected_slice,
            ),
            None => djvu_convert::estimate_source(
                self.total,
                self.fallback_source_dpi
                    .unwrap_or(djvu_convert::DEFAULT_SOURCE_DPI),
                self.fallback_page_metrics.as_deref(),
                selected_slice,
            ),
        })
    }

    fn djvu_preset_allowed(&self, preset: Conversion, cx: &App) -> bool {
        self.djvu_source(self.pages(cx).as_deref())
            .is_none_or(|source| djvu_convert::preset_allowed(source, preset))
    }

    fn export_summary(&self, s: &Strings, cx: &App) -> String {
        if self.target == Target::Split
            && let Some(pages) = self.pages(cx)
        {
            return if pages.is_empty() {
                s.text("print.splitNone").to_owned()
            } else {
                s.text("print.splitSummary")
                    .replace("{count}", &s.format_uint(pages.len() as u64))
                    .replace("{total}", &s.format_uint(u64::from(self.total)))
            };
        }
        match self.scope {
            Row::All => s
                .text("export.summaryAll")
                .replace("{count}", &s.format_uint(u64::from(self.total))),
            Row::Current => s
                .text("export.summaryCurrent")
                .replace("{page}", &self.current_caption),
            Row::Selected => s
                .text("export.summarySelected")
                .replace("{count}", &s.format_uint(self.selection.len() as u64)),
            Row::Range => match self.pages(cx) {
                Some(pages) => s
                    .text("export.summaryRange")
                    .replace("{count}", &s.format_uint(pages.len() as u64)),
                None => s.text("export.summaryRangeHint").to_owned(),
            },
            _ => String::new(),
        }
    }
}

impl Viewer {
    fn start_print_probe(&self, cx: &mut Context<Self>) -> PrintQueues {
        #[cfg(test)]
        let hook = {
            let Some(hook) = TEST_PRINT_QUEUES_PROBE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return PrintQueues::Probe;
            };
            hook
        };
        #[cfg(not(test))]
        if !cfg!(target_os = "linux") {
            return PrintQueues::Probe;
        }

        let id = PRINT_PROBE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let stop = Stop::default();
        let probe_stop = stop.clone();
        let check_stop = stop.clone();
        let task = cx.spawn(async move |viewer, cx| {
            let executor = cx.background_executor().clone();
            #[cfg(test)]
            let result = hook(probe_stop, executor).await;
            #[cfg(not(test))]
            let result = executor
                .clone()
                .spawn(async move { crate::print::queues(&probe_stop, &executor).await })
                .await;
            if !check_stop.stopped()
                && let Ok(queues) = &result
            {
                let queues = queues.clone();
                let _ = viewer.update(cx, |viewer, cx| {
                    if let Some(Dialog {
                        panel: Panel::Output(dialog),
                        selected,
                        ..
                    }) = &mut viewer.controls.dialog
                        && matches!(dialog.target, Target::Print(_))
                        && matches!(
                            &dialog.print_queues,
                            PrintQueues::Pending(probe) if probe.id == id
                        )
                    {
                        let current = dialog.rows().get(*selected).copied();
                        dialog.print_queues = PrintQueues::Decided(queues);
                        if let Some(row) = current
                            && let Some(index) = dialog.rows().iter().position(|r| *r == row)
                        {
                            *selected = index;
                        }
                        cx.notify();
                    }
                });
            }
            result
        });
        PrintQueues::Pending(PrintProbe::new(id, stop, task))
    }

    pub(in crate::viewport) fn open_output(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = self.command_targets(action, crate::shell::commands::Origin::Toolbar, None);
        self.open_output_on(action, targets, false, window, cx);
    }

    /// `open_output` with the resolved `targets` for this command, `named` by a page's own menu.
    pub(in crate::viewport) fn open_output_on(
        &mut self,
        action: Action,
        targets: Targets,
        named: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = match action {
            Action::Reader(Command::Print) => Target::Print(Print {
                layout: self.view_mode,
                ..Default::default()
            }),
            Action::Reader(Command::ExportDocx) => Target::Docx,
            Action::ExportTiff => Target::File(Format::MultipageTiff),
            Action::ExportImages => Target::File(Format::Png),
            Action::ExportPdf | Action::CombinePages => {
                if matches!(
                    self.document.as_ref().map(|doc| &doc.source),
                    Some(super::Source::Djvu(_))
                ) {
                    return;
                }
                Target::ExportPdf
            }
            Action::ConvertDjvu => Target::File(Format::Pdf),
            Action::SplitPages => Target::Split,
            _ => return,
        };
        let total = self.pages().len() as u32;
        if total == 0 {
            return;
        }
        if matches!(target, Target::Docx) && total == 1 {
            self.export_docx_pages(vec![1], self.shown_generation(), cx);
            return;
        }
        let Targets { pages, generation } = targets;
        let selection: Vec<_> = pages
            .into_iter()
            .map(|page| page + 1)
            .filter(|page| *page <= total)
            .collect();
        let print = matches!(target, Target::Print(_));
        let mut layout = crate::output::PdfLayout::default();
        if action == Action::CombinePages {
            layout.combine = true;
            layout.print.layout = match self.view_mode {
                ViewMode::FacingFirstSingle => ViewMode::FacingFirstSingle,
                _ => ViewMode::Facing,
            };
        }
        let split = target == Target::Split;
        if (layout.combine || split) && self.right_to_left() {
            layout.direction = Direction::Rtl;
        }
        let label = cx
            .global::<Settings>()
            .active
            .strings
            .text("print.scopeRange")
            .to_owned();
        let field = cx.new(|cx| Field::range(label, cx).with_inline_style());
        // The input is there before Range is selected. Like PdfPageScopeRadioGroup,
        // choose Range on focus, including focus received through accessibility.
        let range_focus = cx.on_focus(&field.focus_handle(cx), window, |viewer, window, cx| {
            if let Some(Dialog {
                panel: Panel::Output(d),
                ..
            }) = &viewer.controls.dialog
                && d.scope != Row::Range
            {
                viewer.choose_row(Row::Range, 1, window, cx);
            }
        });
        let range_blur = cx.on_blur(&field.focus_handle(cx), window, |viewer, _, cx| {
            if let Some(Dialog {
                panel: Panel::Output(d),
                ..
            }) = &mut viewer.controls.dialog
                && matches!(d.target, Target::Print(_))
            {
                d.range_touched = true;
                cx.notify();
            }
        });
        let range_change = cx.observe(&field, |viewer, _, cx| {
            viewer.refresh_pdf(false, cx);
            cx.notify()
        });
        // One picked page may be only where the reader looks. Several are a choice.
        let whole_book = (layout.combine || split) && !named && selection.len() < 2;
        let scope =
            if whole_book || matches!(target, Target::File(Format::Pdf)) || selection.is_empty() {
                Row::All
            } else {
                Row::Selected
            };
        let (fallback_source_dpi, has_bookmarks, fallback_page_metrics) =
            match self.document.as_ref() {
                Some(doc) => match &doc.source {
                    super::Source::Djvu(djvu) => (
                        djvu.source_dpi,
                        djvu.outline
                            .as_ref()
                            .is_some_and(|outline| !outline.is_empty()),
                        page_metrics_from_boxes(&doc.pages),
                    ),
                    _ => (None, false, None),
                },
                None => (None, false, None),
            };
        let file_name = self
            .shared()
            .map(|doc| doc.read(cx).name())
            .unwrap_or_else(|| {
                cx.global::<Settings>()
                    .active
                    .strings
                    .text("djvu.documentFallback")
                    .to_owned()
            });
        let current = self.page.clamp(1, total as usize) as u32;
        // PdfExportScopeDialog names the printed label beside the PDF page; Print does not.
        let printed = self.page_text();
        let current_caption = if print || printed == current.to_string() {
            current.to_string()
        } else {
            let strings = &cx.global::<Settings>().active.strings;
            let physical = strings
                .text("common.pdfPage")
                .replace("{page}", &current.to_string());
            format!("{printed} · {physical}")
        };
        let print_queues = if print {
            self.start_print_probe(cx)
        } else {
            PrintQueues::Probe
        };
        let dialog = OutputDialog {
            selects: match target {
                Target::ExportPdf => &[
                    Row::Layout,
                    Row::Order,
                    Row::Paper,
                    Row::Orientation,
                    Row::Marks,
                ][..],
                Target::Split => &[Row::Order],
                Target::File(Format::Png | Format::Jpeg | Format::Tiff) => &[Row::Format],
                _ => &[],
            }
            .iter()
            .map(|&row| PdfSelect::new(row, layout.combine || split, target, cx))
            .collect(),
            sizes: self
                .document
                .iter()
                .filter(|_| split)
                .flat_map(|doc| &doc.pages)
                .map(|page| page.turned_size(0))
                .collect(),
            extras: self
                .document
                .as_ref()
                .and_then(|doc| doc.document_extras())
                .unwrap_or((true, true)),
            layout,
            sheet: 1,
            picture: Kept::new(),
            frozen: Default::default(),
            target,
            scope,
            selection,
            generation,
            field,
            total,
            current,
            current_caption,
            conversion: Conversion::default(),
            advanced_open: false,
            bookmarks: true,
            has_bookmarks,
            file_name,
            fallback_page_metrics,
            fallback_source_dpi,
            djvu_info: Kept::new(),
            djvu_info_gen: 0,
            djvu_estimates: Kept::new(),
            _range_change: range_change,
            _range_focus: range_focus,
            _range_blur: range_blur,
            range_touched: false,
            print_queues,
        };
        self.rested = false;
        self.show_panel(Panel::Output(Box::new(dialog)), window, cx);
        if let Some(Dialog {
            panel: Panel::Output(dialog),
            selected,
            ..
        }) = &mut self.controls.dialog
            && let Some(index) = dialog.rows().iter().position(|row| *row == dialog.scope)
        {
            *selected = index;
        }
        if target == Target::File(Format::Pdf) {
            self.start_djvu_info_load(cx);
        } else {
            self.refresh_pdf(false, cx);
        }
    }

    /// Where the keyboard goes when a screen reader chooses the page range.
    #[cfg(test)]
    pub(crate) fn output_range_focus(&self, cx: &App) -> gpui::FocusHandle {
        match &self.controls.dialog {
            Some(Dialog {
                panel: Panel::Output(dialog),
                ..
            }) => dialog.field.focus_handle(cx),
            _ => panic!("no output dialog is open"),
        }
    }

    #[cfg(test)]
    pub(in crate::viewport) fn output_dialog_ids_for_test(&self) -> Option<Vec<String>> {
        match &self.controls.dialog {
            Some(Dialog {
                panel: Panel::Output(dialog),
                ..
            }) => Some(dialog.ids()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(in crate::viewport) fn output_dialog_djvu_ready_for_test(&self) -> bool {
        matches!(
            &self.controls.dialog,
            Some(Dialog {
                panel: Panel::Output(dialog),
                ..
            }) if dialog.djvu_info.current().is_some_and(Result::is_ok)
        )
    }

    fn output_dialog_mut(&mut self) -> Option<&mut OutputDialog> {
        match &mut self.controls.dialog {
            Some(Dialog {
                panel: Panel::Output(dialog),
                ..
            }) => Some(dialog),
            _ => None,
        }
    }

    pub(in crate::viewport) fn pdf_revision(&self, cx: &gpui::App) -> Revision {
        let doc = self.shared()?.read(cx);
        Some((
            doc.key,
            doc.generation,
            doc.edits.as_ref().map(|e| e.generation()),
        ))
    }
    pub(in crate::viewport) fn suspend_pdf(
        &mut self,
        print: Option<&mut crate::output::Source>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let owner = self.shared()?.read(cx).key;
        let revision = self.pdf_revision(cx);
        let d = self.output_dialog_mut()?;
        if d.target != Target::ExportPdf {
            return None;
        }
        if let Some(source) = print
            && revision.is_some()
            && d.frozen.0 == revision
        {
            d.frozen.1.hand_over(source);
        }
        self.pause_pdf();
        let dialog = self.controls.dialog.take()?;
        if self.pane_visible {
            window.focus(&dialog.previous, cx);
        }
        let id = super::super::export::next_export_outcome_seq();
        self.controls.parked.pdf = Some((id, owner, dialog));
        Some(id)
    }
    pub(in crate::viewport) fn finish_pdf(
        &mut self,
        attempt: Option<u64>,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((_, owner, dialog)) = self
            .controls
            .parked
            .pdf
            .take_if(|(id, _, _)| Some(*id) == attempt)
            && restore
            && self.controls.dialog.is_none()
            && let Panel::Output(d) = &dialog.panel
            && self.shared().is_some_and(|doc| doc.read(cx).key == owner)
            && self
                .shared()
                .is_some_and(|doc| doc.read(cx).current(d.generation).is_ok())
            && self.accepts_input()
        {
            if self.pane_visible {
                window.focus(&dialog.focus, cx);
            }
            self.controls.dialog = Some(dialog);
            self.refresh_pdf(false, cx);
            cx.notify();
        }
    }
    pub(in crate::viewport) fn pause_pdf(&mut self) {
        if let Some(d) = self.output_dialog_mut() {
            d.picture.forget();
            d.frozen = Default::default();
        }
    }
    pub(in crate::viewport) fn refresh_pdf(&mut self, navigate: bool, cx: &mut Context<Self>) {
        if !self.pane_visible {
            return;
        }
        let revision = self.pdf_revision(cx);
        let Some(d) = self.output_dialog_mut() else {
            return;
        };
        if d.target != Target::ExportPdf {
            for select in &d.selects {
                select.sync(d.target, d.layout, cx);
            }
            return;
        }
        if d.frozen.0 != revision {
            d.frozen = (revision, Default::default());
        }
        if d.layout.paper == Paper::Original {
            d.layout.print.orientation = Orientation::Auto;
        }
        for select in &d.selects {
            select.sync(d.target, d.layout, cx);
        }
        let Some(pages) = d.pages(cx) else {
            d.sheet = 1;
            d.picture.forget();
            return;
        };
        let mut key = d.request(revision, pages);
        if !navigate
            && !d
                .picture
                .wanted_key()
                .or_else(|| d.picture.shown_key())
                .is_some_and(|old| old.layout == key.layout && old.export == key.export)
        {
            d.sheet = 1;
            key.sheet = 1;
        }

        let stop = Stop::default();
        let cancel = stop.clone();
        let generation = d.generation;
        let frozen = d.frozen.1.clone();
        let current = move |v: &Viewer, key: &PdfRequest, cx: &App| {
            generation == v.shown_generation()
                && key.revision == v.pdf_revision(cx)
                && key.revision.is_some_and(|(_, n, _)| n == generation)
        };
        d.picture.load_staged(
            key,
            (!navigate).then_some(std::time::Duration::from_millis(260)),
            Some(Box::new(move || cancel.stop())),
            cx,
            |v| v.output_dialog_mut().map(|d| &mut d.picture),
            move |v, key, cx| {
                if current(v, key, cx)
                    && let Some(source) = v.output_source(cx)
                {
                    ui::kept::Stage::Read((source, key.clone()))
                } else {
                    ui::kept::Stage::Ready(Err("print.planFailed"))
                }
            },
            move |(source, key)| {
                frozen.read(source, &stop).map(|(source, snapshot)| {
                    key.export
                        .preview_pdf(&source, snapshot, key.layout, key.sheet, &stop)
                })
            },
            move |v, key, result, cx| {
                Some(match result {
                    Ok(Ok((n, p, size, img))) if current(v, key, cx) => {
                        Ok((n, p, size, img.map(super::optimize::image_of)))
                    }
                    Ok(Err(_)) if current(v, key, cx) => Err("print.previewFailed"),
                    Err(error) if current(v, key, cx) => Err(
                        crate::output::OutputNotice::preparation_key(error, "print.planFailed"),
                    ),
                    _ => Err("print.planFailed"),
                })
            },
        );
    }

    fn start_djvu_info_load(&mut self, cx: &mut Context<Self>) {
        let load_gen = {
            let Some(dialog) = self.output_dialog_mut() else {
                return;
            };
            if !matches!(dialog.target, Target::File(Format::Pdf)) {
                return;
            }
            dialog.djvu_info_gen = dialog.djvu_info_gen.wrapping_add(1);
            // Reloading DjVu info invalidates estimates calculated for an earlier load.
            dialog.djvu_estimates.forget();
            dialog.conversion = Conversion::default();
            dialog.advanced_open = false;
            dialog.bookmarks = true;
            dialog.djvu_info_gen
        };
        cx.notify();

        #[cfg(test)]
        let test_result = TEST_DJVU_HOOKS
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|hooks| hooks.info_loader.as_mut().map(|loader| loader()));

        let source = self.output_source(cx);
        let stop = Stop::default();
        let cancel_stop = stop.clone();
        let Some(dialog) = self.output_dialog_mut() else {
            return;
        };
        dialog.djvu_info.load_staged(
            load_gen,
            None,
            Some(Box::new(move || cancel_stop.stop())),
            cx,
            |viewer| viewer.output_dialog_mut().map(|d| &mut d.djvu_info),
            move |_, _, _| {
                #[cfg(test)]
                if let Some(result) = test_result {
                    return crate::ui::kept::Stage::Read(Ok(result));
                }
                match source {
                    Some(src) => {
                        crate::ui::kept::Stage::File(src.grant.path.clone(), Err((src, stop)))
                    }
                    None => crate::ui::kept::Stage::Read(Ok(Err(crate::engine::Error::new(
                        "open",
                        "DjVu source unavailable",
                    )))),
                }
            },
            |prepared: Result<
                Result<DjvuConvertInfo, crate::engine::Error>,
                (crate::output::Source, Stop),
            >| match prepared {
                Ok(result) => result,
                Err((src, stop)) => djvu_convert::load_info(&src, &stop),
            },
            |viewer, _, result, cx| viewer.apply_djvu_info_result(result, cx),
        );
    }

    fn apply_djvu_info_result(
        &mut self,
        result: Result<DjvuConvertInfo, crate::engine::Error>,
        cx: &mut Context<Self>,
    ) -> Option<Result<DjvuConvertInfo, String>> {
        let should_estimate = {
            let dialog = self.output_dialog_mut()?;
            match &result {
                Ok(info) => {
                    dialog.total = info.page_count.max(1);
                    dialog.current = dialog.current.clamp(1, dialog.total);
                    dialog.has_bookmarks = info.has_bookmarks;
                    dialog.advanced_open
                }
                Err(_) => false,
            }
        };
        let mapped = match result {
            Ok(info) => Some(Ok(info)),
            Err(error) if error.code == "cancelled" => None,
            Err(error) => {
                crate::app_log::error(&format!("DjVu information failed: {error}"));
                let path = self.document.as_ref().map(|doc| doc.path.as_path());
                let strings = &cx.global::<Settings>().active.strings;
                Some(Err(djvu_info_error_message(&error, path, strings)))
            }
        };
        if should_estimate {
            let entity = cx.entity();
            cx.defer(move |cx| {
                entity.update(cx, |viewer, cx| viewer.start_djvu_estimates_load(cx));
            });
        }
        mapped
    }

    fn set_advanced_open(&mut self, open: bool, cx: &mut Context<Self>) {
        let should_load = {
            let Some(dialog) = self.output_dialog_mut() else {
                return;
            };
            let was_open = dialog.advanced_open;
            dialog.advanced_open = open;
            open && !was_open
        };
        cx.notify();
        if should_load {
            self.start_djvu_estimates_load(cx);
        }
    }

    fn start_djvu_estimates_load(&mut self, cx: &mut Context<Self>) {
        let (load_gen, info) = {
            let Some(dialog) = self.output_dialog_mut() else {
                return;
            };
            if !matches!(dialog.target, Target::File(Format::Pdf)) {
                return;
            }
            let Some(info) = dialog.djvu_info_ok().cloned() else {
                return;
            };
            (dialog.djvu_info_gen, info)
        };

        #[cfg(test)]
        let test_result = TEST_DJVU_HOOKS
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|hooks| hooks.estimate_loader.as_mut().map(|loader| loader(&info)));

        let source = self.output_source(cx);
        let stop = Stop::default();
        let cancel_stop = stop.clone();
        let Some(dialog) = self.output_dialog_mut() else {
            return;
        };
        let started = dialog.djvu_estimates.load_staged(
            load_gen,
            None,
            Some(Box::new(move || cancel_stop.stop())),
            cx,
            |viewer| viewer.output_dialog_mut().map(|d| &mut d.djvu_estimates),
            move |_, _, _| {
                #[cfg(test)]
                if let Some(result) = test_result {
                    return crate::ui::kept::Stage::Read(Ok(result));
                }
                match source {
                    Some(src) => {
                        crate::ui::kept::Stage::File(src.grant.path.clone(), Err((src, info, stop)))
                    }
                    None => crate::ui::kept::Stage::Ready(Vec::new()),
                }
            },
            |prepared: Result<
                Result<Vec<SizeEstimate>, crate::engine::Error>,
                (crate::output::Source, DjvuConvertInfo, Stop),
            >| match prepared {
                Ok(result) => result,
                Err((src, info, stop)) => djvu_convert::estimate_sizes(&src, &info, &stop),
            },
            |_, _, result, _| Some(result.unwrap_or_default()),
        );
        if started {
            cx.notify();
        }
    }

    fn change_print(&mut self, row: Row, change: impl Fn(&mut Print), cx: &mut Context<Self>) {
        if let Some(Dialog {
            panel: Panel::Output(dialog),
            selected,
            ..
        }) = &mut self.controls.dialog
        {
            if !dialog.rows().contains(&row) {
                return;
            }
            if let Target::Print(options) = &mut dialog.target {
                change(options);
                if let Some(index) = dialog.rows().iter().position(|r| *r == row) {
                    *selected = index;
                }
                cx.notify();
            }
        }
    }

    fn set_conversion_preset(&mut self, preset: Conversion, cx: &mut Context<Self>) {
        let should_load_estimates = {
            let Some(Dialog {
                panel: Panel::Output(dialog),
                ..
            }) = &self.controls.dialog
            else {
                return;
            };
            if matches!(dialog.target, Target::File(Format::Pdf)) {
                if !dialog.djvu_preset_allowed(preset, cx) {
                    return;
                }
                if !preset.is_compact() && dialog.djvu_estimates.is_waiting() {
                    return;
                }
            }
            let was_open = dialog.advanced_open;
            !preset.is_compact() && !was_open
        };
        if let Some(Dialog {
            panel: Panel::Output(dialog),
            ..
        }) = &mut self.controls.dialog
        {
            if !preset.is_compact() {
                dialog.advanced_open = true;
            }
            dialog.conversion = preset;
            cx.notify();
        }
        if should_load_estimates {
            self.start_djvu_estimates_load(cx);
        }
    }

    fn choose_row(&mut self, row: Row, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let mut toggle_advanced: Option<bool> = None;
        let mut start_estimates = false;
        {
            let revision = self.pdf_revision(cx);
            let blocked =
                matches!(row, Row::Apply | Row::PrintLayout) && self.text_source(cx).is_none();
            let Some(Dialog {
                panel: Panel::Output(d),
                focus,
                selected,
                ..
            }) = &mut self.controls.dialog
            else {
                return;
            };
            let rows = d.rows();
            let Some(index) = rows.iter().position(|r| *r == row) else {
                return;
            };
            *selected = index;
            window.focus(focus, cx);
            if let Some(select) = d.selects.iter().find(|select| select.row == row) {
                select
                    .field
                    .update(cx, |field, cx| field.cycle(delta, window, cx));
                return;
            }
            match row {
                Row::All | Row::Current | Row::Selected | Row::Range => {
                    d.scope = row;
                    if row == Row::Range {
                        window.focus(&d.field.focus_handle(cx), cx);
                    }
                }
                Row::Layout | Row::Orientation | Row::Scale => {
                    let Target::Print(options) = &mut d.target else {
                        return;
                    };
                    if row == Row::Layout {
                        options.layout = chooser::step(&LAYOUTS, options.layout, delta);
                    } else if row == Row::Scale {
                        options.actual_size ^= true;
                    } else {
                        options.orientation =
                            chooser::step(&ORIENTATIONS, options.orientation, delta);
                    }
                }
                Row::Conversion => {
                    let allowed_presets: Vec<_> = Conversion::COMPACT_ALL
                        .into_iter()
                        .chain(Conversion::DIRECT_ALL)
                        .filter(|&preset| {
                            d.djvu_preset_allowed(preset, cx)
                                && (preset.is_compact() || !d.djvu_estimates.is_waiting())
                        })
                        .collect();
                    if !allowed_presets.is_empty() {
                        d.conversion = chooser::step(&allowed_presets, d.conversion, delta);
                        if !d.conversion.is_compact() && !d.advanced_open {
                            d.advanced_open = true;
                            start_estimates = true;
                        }
                    }
                }
                Row::AdvancedRaster => {
                    toggle_advanced = Some(!d.advanced_open);
                }
                Row::Bookmarks => {
                    if d.has_bookmarks {
                        d.bookmarks = !d.bookmarks;
                    }
                }
                Row::Close | Row::Cancel => {
                    self.dismiss(window, cx);
                    return;
                }
                Row::CleanUpScan => {
                    self.dismiss(window, cx);
                    let target = self.document.as_ref().map(|doc| doc.id);
                    let action = Action::Reader(Command::ScanCleanup);
                    let origin = crate::shell::commands::Origin::Menu;
                    self.dispatch(action, origin, target, window, cx);
                    return;
                }
                Row::Format | Row::Paper | Row::Order | Row::Marks => return,
                Row::FirstSingle => {
                    d.layout.print.layout = match d.layout.print.layout {
                        ViewMode::FacingFirstSingle => ViewMode::Facing,
                        _ => ViewMode::FacingFirstSingle,
                    }
                }
                Row::Attachments => {
                    d.layout.extras.include_attachments = !d.layout.extras.include_attachments
                }
                Row::Metadata => {
                    d.layout.extras.include_metadata = !d.layout.extras.include_metadata
                }
                Row::Retry if d.target == Target::File(Format::Pdf) => {
                    return self.start_djvu_info_load(cx);
                }
                Row::Retry => d.picture.forget(),
                Row::Previous => d.sheet = d.sheet.saturating_sub(1).max(1),
                Row::Next => d.sheet = (d.sheet + 1).min(d.sheets()),
                Row::Apply | Row::PrintLayout => {
                    let Some(pages) = d.pages(cx).filter(|pages| !pages.is_empty()) else {
                        if d.scope == Row::Range {
                            d.range_touched = true;
                            window.focus(&d.field.focus_handle(cx), cx);
                        }
                        cx.notify();
                        return;
                    };
                    if !d.conversion_ready(d.djvu_source(Some(&pages))) {
                        return;
                    }
                    let conversion = d.conversion;
                    let (target, bookmarks) = (d.target, d.bookmarks && d.has_bookmarks);
                    let scale_by_system = d.scale_by_system();
                    let print_queues = if matches!(target, Target::Print(_)) {
                        std::mem::replace(&mut d.print_queues, PrintQueues::Probe)
                    } else {
                        PrintQueues::Probe
                    };
                    let (generation, direction) = (d.generation, d.layout.direction);
                    if target == Target::ExportPdf {
                        let key = d.request(revision, pages);
                        if blocked || !d.accepts(&key) {
                            self.refresh_pdf(false, cx);
                            return;
                        }
                        let layout = crate::output::PdfLayout {
                            expected: Some(key.layout.groups(key.export.pages.len()).len as u32),
                            ..key.layout
                        };
                        let mut request = key.export;
                        if row == Row::PrintLayout {
                            self.prepare_print(
                                std::mem::take(&mut request.pages),
                                generation,
                                PrintQueues::Probe,
                                window,
                                cx,
                                move |source, pages, stop, progress| {
                                    request.pages = pages;
                                    request.prepare_layout(layout, source, stop, progress)
                                },
                            );
                        } else {
                            d.picture.cancel_pending();
                            let mut frozen = d.frozen.1.clone();
                            let Some(mut source) = self.output_source(cx) else {
                                self.open_error("errors.export.writeFailed", None, cx);
                                return;
                            };
                            frozen.hand_over(&mut source);
                            let dialog = self.controls.dialog.take();
                            self.confirm_pdf_copy(window, cx, move |v, accepted, w, cx| {
                                v.controls.dialog = dialog;
                                if accepted && revision == v.pdf_revision(cx) {
                                    let clicked = Some((layout, source));
                                    v.choose_layout(request, clicked, generation, w, cx)
                                } else {
                                    if v.pane_visible
                                        && let Some(d) = &v.controls.dialog
                                    {
                                        w.focus(&d.focus, cx);
                                    }
                                    v.refresh_pdf(false, cx);
                                }
                                cx.notify();
                            });
                        }
                        return;
                    }
                    self.dismiss(window, cx);
                    match target {
                        Target::Docx => self.export_docx_pages(pages, generation, cx),
                        Target::File(format) => self.choose_output(
                            Export {
                                format,
                                pages,
                                conversion,
                                bookmarks,
                            },
                            generation,
                            window,
                            cx,
                        ),
                        Target::Print(mut print) => {
                            if scale_by_system {
                                print.actual_size = false;
                            }
                            self.start_print(print, pages, generation, print_queues, window, cx)
                        }
                        Target::Split => {
                            let pages = pages.into_iter().map(|page| page - 1).collect();
                            self.after_note(window, cx, move |viewer, _, cx| {
                                let op = PageOp::Split { pages, direction };
                                viewer.run_page_op(op, generation, cx);
                            })
                        }
                        Target::ExportPdf => unreachable!(),
                    }
                    return;
                }
            }
        }
        if let Some(open) = toggle_advanced {
            self.set_advanced_open(open, cx);
            return;
        }
        self.refresh_pdf(matches!(row, Row::Previous | Row::Next | Row::Retry), cx);
        if start_estimates {
            self.start_djvu_estimates_load(cx);
        }
        cx.notify();
    }

    pub(super) fn output_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(Dialog {
            panel: Panel::Output(d),
            focus,
            selected,
            scroll,
            ..
        }) = &mut self.controls.dialog
        else {
            return false;
        };
        let rows = d.rows();
        if d.selects.iter().any(|f| f.field.read(cx).is_open()) {
            return false;
        }
        let key = event.keystroke.key.as_str();
        let in_field = d.field.focus_handle(cx).is_focused(window);
        // A focused page range is the Range row, however it got the focus.
        if in_field && let Some(range) = rows.iter().position(|row| *row == Row::Range) {
            *selected = range;
        }
        let row = rows[(*selected).min(rows.len().saturating_sub(1))];
        if matches!(key, "enter" | "space")
            && !in_field
            && let Some(f) = d.selects.iter().find(|f| f.row == row)
        {
            f.field.update(cx, |field, cx| field.open(window, cx));
            return true;
        }
        match key {
            "pageup" | "pagedown" | "home" | "end"
                if !in_field && matches!(row, Row::Previous | Row::Next) =>
            {
                let total = d.sheets();
                d.sheet = match key {
                    "home" => 1,
                    "end" => total,
                    "pageup" => d.sheet.saturating_sub(1).max(1),
                    _ => (d.sheet + 1).min(total),
                };
                self.refresh_pdf(true, cx);
            }
            "escape" => self.dismiss(window, cx),
            "tab" | "down" | "up" if !in_field || key == "tab" => {
                let back = key == "up" || (key == "tab" && event.keystroke.modifiers.shift);
                *selected = (*selected + if back { rows.len() - 1 } else { 1 }) % rows.len();
                scroll.scroll_to_item(*selected);
                // The chosen Range is its text field.
                if key == "tab" && rows[*selected] == Row::Range && d.scope == Row::Range {
                    window.focus(&d.field.focus_handle(cx), cx);
                } else {
                    window.focus(focus, cx);
                }
            }
            "left" | "right" if !in_field && row.cycles() => {
                self.choose_row(row, if key == "left" { -1 } else { 1 }, window, cx)
            }
            "enter"
                if !in_field && !event.is_held && row == d.scope && d.target != Target::Split =>
            {
                self.choose_row(Row::Apply, 1, window, cx)
            }
            "enter" | "space" if !in_field && !event.is_held => self.choose_row(row, 1, window, cx),
            _ => {}
        }
        cx.notify();
        true
    }

    pub(super) fn output_overlay(
        &self,
        dialog: &Dialog,
        d: &OutputDialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let s = settings.active.strings.clone();
        let split = d.target == Target::Split;
        let title = if split || d.target == Target::ExportPdf {
            s.text(d.title()).trim_end_matches(['…', '.']).to_owned()
        } else {
            s.text(d.title()).to_owned()
        };
        let print = matches!(d.target, Target::Print(_));
        let pdf = d.target == Target::ExportPdf;
        let djvu = d.target == Target::File(Format::Pdf);
        let rows = d.rows();
        let active_row = dialog
            .focus
            .is_focused(window)
            .then(|| rows.get(dialog.selected).copied())
            .flatten();
        let selected_pages = d.pages(cx);
        let djvu_source = d.djvu_source(selected_pages.as_deref());
        let can_apply = selected_pages.as_ref().is_some_and(|p| !p.is_empty())
            && d.conversion_ready(djvu_source);
        let show_range_error = selected_pages.is_none()
            && (pdf
                || (d.scope == Row::Range
                    && !d.field.read(cx).text().trim().is_empty()
                    && (!print
                        || d.range_touched
                        || !d.field.focus_handle(cx).is_focused(window))));

        let scale = Look::of(cx).scale(window);
        let pad = |value: f32| px(value * scale);
        let mut body = div()
            .id("output-rows")
            .role(Role::Group)
            .flex()
            .flex_col()
            .flex_none()
            .gap(pad(if pdf {
                tokens::SPACE_3XL
            } else {
                tokens::SPACE_12XL
            }))
            .on_action(cx.listener(|viewer, _: &field::CommitSearch, window, cx| {
                viewer.choose_row(Row::Apply, 1, window, cx)
            }))
            .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                viewer.dismiss(window, cx)
            }));

        let dpi_range = djvu.then(|| d.djvu_dpi_range(cx)).flatten();
        // DjVu conversion metadata header (file, page count with loading state,
        // source resolution DPI) + error alert with Retry button.
        if djvu {
            let pages_text = if let Some(info) = d.djvu_info_ok() {
                s.format_uint(u64::from(info.page_count))
            } else if d.djvu_info.waiting_shown() {
                s.text("common.loading").to_owned()
            } else {
                "-".to_owned()
            };
            let dpi_text = if let Some(range) = dpi_range {
                dpi_label(&s, range, 1)
            } else if d.djvu_info.waiting_shown() {
                s.text("common.loading").to_owned()
            } else {
                "-".to_owned()
            };
            // Measure the 3 metadata labels so the label column shrinks to fit its
            // content (capped at 50% of the dialog body), matching Stable's
            // `grid-template-columns: fit-content(50%) minmax(0, 1fr)`.
            let meta_font_size = pad(tokens::TEXT_SIZE_BODY_SM);
            let meta_font = window.text_style().font();
            let dialog_inner_w = ((tokens::MODAL_MAX_WIDTH * scale)
                .min(f32::from(window.viewport_size().width) - tokens::OVERLAY_VIEWPORT_GUTTER)
                - 64.0 * scale)
                .max(120.0);
            let max_label_w = dialog_inner_w * 0.5;
            let label_w = [
                "djvu.convertDialog.file",
                "sidebar.pages",
                "djvu.convertDialog.sourceResolution",
            ]
            .into_iter()
            .map(|key| {
                let text = s.text(key);
                let run = gpui::TextRun {
                    len: text.len(),
                    font: meta_font.clone(),
                    color: theme.muted,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                f32::from(
                    window
                        .text_system()
                        .shape_line(
                            SharedString::from(text.to_owned()),
                            meta_font_size,
                            &[run],
                            None,
                        )
                        .width,
                )
            })
            .fold(0.0_f32, f32::max)
            .ceil()
            .min(max_label_w);
            let meta_row = |id: &'static str, label_key: &'static str, value: String| {
                div()
                    .id(id)
                    .flex()
                    .items_start()
                    .gap(pad(tokens::SPACE_3XL))
                    .text_size(meta_font_size)
                    .line_height(gpui::relative(tokens::LINE_HEIGHT_XS))
                    .child(
                        div()
                            .flex_none()
                            .w(px(label_w))
                            .text_color(theme.muted)
                            .whitespace_normal()
                            .child(s.text(label_key).to_owned()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .whitespace_normal()
                            .child(value),
                    )
            };
            body = body.child(
                div()
                    .id("djvu-convert-meta")
                    .debug_selector(|| "djvu-convert-meta".into())
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(pad(tokens::SPACE_SM))
                    .child(meta_row(
                        "djvu-meta-file",
                        "djvu.convertDialog.file",
                        d.file_name.clone(),
                    ))
                    .child(meta_row("djvu-meta-pages", "sidebar.pages", pages_text))
                    .child(meta_row(
                        "djvu-meta-dpi",
                        "djvu.convertDialog.sourceResolution",
                        dpi_text,
                    )),
            );
            if let Some(error_text) = d.djvu_info_error() {
                let error_text = error_text.to_owned();
                let retry_label = s.text("common.retry").to_owned();
                body = body.child(
                    div()
                        .id("djvu-convert-info-error")
                        .debug_selector(|| "djvu-convert-info-error".into())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(pad(tokens::SPACE_MD))
                        .px(pad(tokens::SPACE_MD))
                        .py(pad(tokens::SPACE_SM))
                        .rounded(pad(tokens::CONTROL_RADIUS))
                        .border_1()
                        .border_color(theme.error)
                        .text_size(pad(tokens::FONT_SIZE_XS))
                        .line_height(gpui::relative(tokens::LINE_HEIGHT_XS))
                        .text_color(theme.error)
                        .child(
                            div()
                                .id("djvu-convert-info-error-text")
                                .message(Voice::Alert, error_text.clone())
                                .min_w_0()
                                .flex_1()
                                .whitespace_normal()
                                .child(error_text),
                        )
                        .child(
                            Button::outline("djvu-convert-info-retry", retry_label, theme, scale)
                                .small()
                                .hosted(active_row == Some(Row::Retry))
                                .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                    viewer.choose_row(Row::Retry, 1, window, cx);
                                })),
                        ),
                );
            }
        }

        let scope_rows: Vec<Row> = [Row::All, Row::Current, Row::Selected, Row::Range]
            .into_iter()
            .filter(|row| {
                (*row != Row::Current || !d.layout.combine)
                    && (*row != Row::Selected || !djvu || !d.selection.is_empty())
            })
            .collect();
        let cursor = active_row.and_then(|active| scope_rows.iter().position(|row| *row == active));
        let mut scope = ui::RadioGroup::new(
            "output-scope-group",
            s.text(if print || split || d.layout.combine {
                "sidebar.pages"
            } else {
                "export.scopeLabel"
            })
            .to_owned(),
            cursor,
        );
        for (index, row) in scope_rows.iter().copied().enumerate() {
            let entity = cx.entity();
            scope = scope.option(ui::ChoiceRow::new(
                ("output-row", index),
                d.caption(row, &s),
                d.scope == row,
                Press::task(
                    row != Row::Selected || !d.selection.is_empty(),
                    move |window, cx| {
                        entity.update(cx, |viewer, cx| viewer.choose_row(row, 1, window, cx))
                    },
                ),
            ));
        }

        // Print and raster export keep the range field in place as scopes change.
        let range = div()
            .debug_selector(|| "scope-range".into())
            .flex_none()
            .ml(pad(tokens::SPACE_16XL))
            .max_w(pad(tokens::CONTENT_WIDTH_XS))
            .child(
                ui::text_field(
                    &d.field,
                    "output-range-input",
                    s.text("print.rangePlaceholder").to_owned(),
                    cx,
                )
                .invalid(show_range_error),
            );
        let (id, voice, color, summary) = if show_range_error {
            (
                "output-error",
                Voice::Alert,
                theme.error,
                if pdf {
                    s.text(if d.scope == Row::Range {
                        "crop.invalidRange"
                    } else {
                        "export.selectionTooLarge"
                    })
                    .replace("{total}", &d.total.to_string())
                } else {
                    s.text("print.invalidRange").to_owned()
                },
            )
        } else if let Target::Print(options) = d.target {
            (
                "print-summary",
                Voice::Status,
                theme.text,
                print_summary(&s, options, selected_pages.as_ref().map_or(0, Vec::len)),
            )
        } else {
            (
                "export-summary",
                Voice::Status,
                theme.muted,
                d.export_summary(&s, cx),
            )
        };
        let summary = div()
            .id(id)
            .debug_selector(|| id.to_owned())
            .message(voice, summary.clone())
            .flex_none()
            .text_size(pad(tokens::TEXT_SIZE_BODY_SM))
            .line_height(gpui::relative(tokens::LINE_HEIGHT_XS))
            .text_color(color)
            .whitespace_normal()
            .child(summary);
        let scope = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(pad(tokens::SPACE_3XL))
            .when(djvu, |el| {
                el.pt(pad(tokens::SPACE_SM))
                    .border_t_1()
                    .border_color(theme.border)
            })
            .child(scope)
            .when(!djvu || d.scope == Row::Range, |el| el.child(range));
        let mut scope = Some(scope);
        if !djvu {
            body = body.children(scope.take());
        }
        let mut summary = Some(summary);
        if let Target::Print(options) = d.target {
            body = body
                .child(OutputDialog::print_options(
                    options,
                    d.scale_by_system(),
                    active_row,
                    window,
                    cx,
                ))
                .children(summary.take())
                .child(
                    div()
                        .flex_none()
                        .text_size(pad(tokens::FONT_SIZE_XS))
                        .line_height(gpui::relative(tokens::LINE_HEIGHT_XS))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(s.text("print.systemDialogHint").to_owned()),
                );
        }

        // DjVu Convert dialog: shared RadioCardGroup (table variant), Disclosure for
        // Advanced raster presets with lazy size estimates, and shared Checkbox for bookmarks.
        if let Some(source) = djvu_source {
            let method_label = s.text("djvu.convertDialog.method").to_owned();
            let recommended_word = s.text("optimizePdf.recommended").to_owned();
            let size_note = s
                .text("djvu.convertDialog.sourceDetailCompactSizeNote")
                .to_owned();

            let compact_cards: Vec<RadioCard<Conversion>> = Conversion::COMPACT_ALL
                .into_iter()
                .map(|preset| {
                    let mut card = RadioCard::new(preset, s.text(preset.label()).to_owned())
                        .description(format!("{}\n{size_note}", s.text(preset.description())));
                    if preset == Conversion::CompactBalanced {
                        card = card.badge(
                            Badge::new(recommended_word.clone())
                                .tone(BadgeTone::Primary)
                                .variant(BadgeVariant::Subtle)
                                .size(BadgeSize::Xs),
                        );
                    }
                    card
                })
                .collect();
            let compact_entity = cx.entity();
            let compact_heading = div()
                .text_size(pad(tokens::TEXT_SIZE_BODY))
                .line_height(gpui::relative(tokens::LINE_HEIGHT_XS))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.strong)
                .child(method_label.clone());
            let compact_group = RadioCardGroup::new(
                "djvu-compact-presets",
                method_label,
                compact_cards,
                d.conversion.is_compact().then_some(d.conversion),
            )
            .variant(RadioCardVariant::Table)
            .spaced(true)
            .hide_legend(true)
            .on_change(move |preset, _, cx| {
                compact_entity.update(cx, |viewer, cx| {
                    viewer.set_conversion_preset(preset, cx);
                });
            });

            let adv_label = s.text("djvu.convertDialog.advancedRaster").to_owned();
            let total_pages = d.djvu_info_ok().map_or(d.total, |info| info.page_count);
            let eff_pages = selected_pages
                .as_ref()
                .map_or(total_pages, |pages| (pages.len() as u32).max(1));
            let recommended_direct = djvu_convert::recommended_direct_subsample(eff_pages, source);
            let direct_cards: Vec<RadioCard<Conversion>> = Conversion::DIRECT_ALL
                .into_iter()
                .map(|preset| {
                    let sub = preset.subsample();
                    let estimate = d
                        .djvu_estimates_slice()
                        .iter()
                        .find(|e| e.subsample == sub)
                        .copied();
                    let allowed = djvu_convert::preset_allowed(source, preset);
                    let estimate_loading = d.djvu_estimates.waiting_shown() && estimate.is_none();
                    let disabled = !allowed || d.djvu_estimates.controls_dimmed();
                    let base_desc = s.text(preset.description());
                    let desc = if !allowed {
                        base_desc.to_owned()
                    } else if estimate_loading {
                        format!("{base_desc}\n{}", s.text("djvu.convertDialog.estimating"))
                    } else if let Some(est) = estimate {
                        let bytes = est.bytes_for_pages(eff_pages, total_pages);
                        if bytes > 0 {
                            format!("{base_desc}\n~{}", s.format_bytes(bytes))
                        } else {
                            base_desc.to_owned()
                        }
                    } else {
                        base_desc.to_owned()
                    };
                    let mut card = RadioCard::new(preset, s.text(preset.label()).to_owned())
                        .description(desc)
                        .refused(disabled);
                    if let Some(range) = dpi_range {
                        card = card.title_meta(dpi_label(&s, range, sub));
                    }
                    if allowed && sub == recommended_direct {
                        card = card.badge(
                            Badge::new(recommended_word.clone())
                                .tone(BadgeTone::Neutral)
                                .variant(BadgeVariant::Subtle)
                                .size(BadgeSize::Xs),
                        );
                    }
                    if !allowed {
                        card = card
                            .reason(s.text("djvu.convertDialog.directDisabledReason").to_owned());
                    }
                    card
                })
                .collect();
            let direct_entity = cx.entity();
            let direct_group = RadioCardGroup::new(
                "djvu-direct-presets",
                adv_label.clone(),
                direct_cards,
                (!d.conversion.is_compact()).then_some(d.conversion),
            )
            .variant(RadioCardVariant::Table)
            .spaced(true)
            .hide_legend(true)
            .on_change(move |preset, _, cx| {
                direct_entity.update(cx, |viewer, cx| {
                    viewer.set_conversion_preset(preset, cx);
                });
            });

            let adv_entity = cx.entity();
            let disclosure = Disclosure::new(
                "djvu-advanced-toggle",
                adv_label,
                d.advanced_open,
                move |open, _, cx| {
                    adv_entity.update(cx, |viewer, cx| viewer.set_advanced_open(open, cx));
                },
            )
            .caret_side(CaretSide::Leading)
            .child(
                div()
                    .id("djvu-direct-presets-wrap")
                    .debug_selector(|| "djvu-direct-presets".into())
                    .flex()
                    .flex_col()
                    .gap(pad(tokens::SPACE_LG))
                    .pt(pad(tokens::SPACE_SM))
                    .child(
                        div()
                            .text_size(pad(tokens::FONT_SIZE_XS))
                            .line_height(gpui::relative(tokens::LINE_HEIGHT_XS))
                            .text_color(theme.muted)
                            .whitespace_normal()
                            .child(s.text("djvu.convertDialog.jpegHint").to_owned()),
                    )
                    .child(direct_group),
            );

            let presets = div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(pad(tokens::SPACE_3XL))
                .pt(pad(tokens::SPACE_12XL))
                .border_t_1()
                .border_color(theme.border)
                .child(compact_heading)
                .child(compact_group)
                .child(div().pt(pad(tokens::SPACE_MD)).child(disclosure));

            let bm_label = s.text("djvu.convertDialog.preserveBookmarks").to_owned();
            let bm_available = d.djvu_info_ok().is_some_and(|info| info.has_bookmarks);
            let bm_no_bookmarks = d.djvu_info_ok().is_some_and(|info| !info.has_bookmarks);
            let bm_checked = d.bookmarks && bm_available;
            let bm_entity = cx.entity();
            let bm_row = div()
                .id("djvu-preserve-bookmarks")
                .debug_selector(|| "djvu-preserve-bookmarks".into())
                .flex_none()
                .pt(pad(tokens::SPACE_SM))
                .when(bm_no_bookmarks, |el| {
                    el.app_tooltip(s.text("bookmarks.noBookmarks").to_owned(), "")
                })
                .child(
                    Checkbox::new("djvu-preserve-bookmarks-cb", bm_checked)
                        .label(bm_label)
                        .size(CheckboxSize::Md)
                        .press(Press::when(bm_available, move |&checked, _, cx| {
                            bm_entity.update(cx, |viewer, cx| {
                                if let Some(Dialog {
                                    panel: Panel::Output(out),
                                    ..
                                }) = &mut viewer.controls.dialog
                                    && out.has_bookmarks
                                {
                                    out.bookmarks = checked;
                                    cx.notify();
                                }
                            });
                        })),
                );
            body = body
                .child(presets)
                .children(scope.take())
                .when(show_range_error, |el| el.children(summary.take()))
                .child(bm_row);
        }

        // Format picker for raster image export (`ui::Select`) + live export summary for DOCX / Images / TIFF.
        if let Some(select) = d.selects.iter().find(|f| f.row == Row::Format) {
            let format_label = s.text("export.format").to_owned();
            body = body.child(
                div()
                    .id("output-format-row")
                    .debug_selector(|| "output-format-row".into())
                    .control_states(theme.raised, active_row == Some(Row::Format))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(pad(tokens::SPACE_6XL))
                    .flex_none()
                    .child(
                        div()
                            .text_size(pad(tokens::TEXT_SIZE_BODY_SM))
                            .line_height(gpui::relative(tokens::LINE_HEIGHT_XS))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(format_label.clone()),
                    )
                    .child(
                        div().w(pad(140.0)).child(
                            ui::select(&select.field, "output-image-format", format_label, cx)
                                .active(active_row == Some(Row::Format)),
                        ),
                    ),
            );
        }
        let select_row = |row: Row| {
            let select = d.selects.iter().find(|f| f.row == row)?;
            let label = d.caption(row, &s);
            Some(
                div()
                    .id(("pdf-setting", row as usize))
                    .when(
                        row == Row::Layout || row == Row::Order && d.layout.combine,
                        |el| el.mt(pad(tokens::SPACE_3XL)),
                    )
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(pad(tokens::SPACE_MD))
                    .control_states(theme.raised, active_row == Some(row))
                    .child(
                        div()
                            .w(pad(112.))
                            .flex_none()
                            .text_size(pad(tokens::TEXT_SIZE_BODY_SM))
                            .child(label.clone()),
                    )
                    .child(
                        div().min_w_0().flex_1().child(
                            ui::select(&select.field, ("pdf-select", row as usize), label, cx)
                                .whole_label()
                                .active(active_row == Some(row))
                                .access(Access::when(row != Row::Marks || !d.layout.imposed())),
                        ),
                    ),
            )
        };
        if split {
            body = body.children(select_row(Row::Order)).child(
                div()
                    .flex()
                    .items_center()
                    .gap(pad(tokens::SPACE_MD))
                    .text_size(pad(tokens::TEXT_SIZE_BODY_SM))
                    .text_color(theme.muted)
                    .child(div().min_w_0().child(s.text("print.splitScan").to_owned()))
                    .child(
                        Button::quiet(
                            "split-clean-up-scan",
                            d.caption(Row::CleanUpScan, &s),
                            theme,
                            scale,
                        )
                        .hosted(active_row == Some(Row::CleanUpScan))
                        .on_click(cx.listener(
                            |v, _: &ClickEvent, w, cx| v.choose_row(Row::CleanUpScan, 1, w, cx),
                        )),
                    ),
            );
        }
        if !djvu && (!pdf || show_range_error) {
            let narrow_summary = window.viewport_size().width < px(27.0 * tokens::FONT_SIZE_BASE);
            body = body.children(summary.take().map(|summary_el| {
                div()
                    .flex_none()
                    .pt(pad(tokens::SPACE_9XL))
                    .border_t_1()
                    .border_color(theme.border)
                    .when(narrow_summary, |el| {
                        el.min_h(pad(tokens::TEXT_SIZE_BODY_SM
                            * tokens::LINE_HEIGHT_XS
                            * 2.0))
                    })
                    .child(summary_el)
            }));
        }

        let blocked = pdf && self.text_source(cx).is_none();
        let ready = !blocked
            && pdf
            && selected_pages
                .is_some_and(|pages| d.accepts(&d.request(self.pdf_revision(cx), pages)));
        let body = if pdf {
            let handle = cx.entity();
            let nav = |row: Row, disabled: bool| {
                let viewer = handle.clone();
                let icon = if row == Row::Previous {
                    "ph:caret-left"
                } else {
                    "ph:caret-right"
                };
                ui::IconButton::new(("pdf-nav", row as usize), icon, d.caption(row, &s))
                    .active(active_row == Some(row))
                    .size(pad(tokens::CONTROL_HEIGHT_SM))
                    .icon_size(pad(tokens::CONTROL_ICON_SM))
                    .bg(if active_row == Some(row) {
                        theme.raised.on
                    } else {
                        theme.chrome
                    })
                    .border_color(theme.border)
                    .press(Press::when(!disabled, move |_, w, cx| {
                        viewer.update(cx, |v, cx| v.choose_row(row, 1, w, cx))
                    }))
            };
            let mut rows = d.rows();
            if d.layout.imposed() && !d.layout.combine {
                rows.push(Row::Marks);
            }
            for row in rows {
                if let Some(select) = select_row(row) {
                    body = body.child(select);
                }
                let checked = match row {
                    Row::Metadata => Some(!d.layout.extras.include_metadata),
                    Row::Attachments => Some(!d.layout.extras.include_attachments),
                    Row::FirstSingle => Some(d.layout.print.layout == ViewMode::FacingFirstSingle),
                    _ => None,
                };
                if let Some(checked) = checked {
                    let viewer = handle.clone();
                    body = body.child(
                        div()
                            .id(("pdf-extra-row", row as usize))
                            .control_states(theme.raised, active_row == Some(row))
                            .child(
                                Checkbox::new(("pdf-extras", row as usize), checked)
                                    .label(d.caption(row, &s))
                                    .active(active_row == Some(row))
                                    .on_change(move |_, w, cx| {
                                        viewer.update(cx, |v, cx| v.choose_row(row, 1, w, cx))
                                    }),
                            ),
                    );
                }
            }
            let note = |key| {
                div()
                    .text_color(theme.muted)
                    .text_size(pad(tokens::TEXT_SIZE_BODY_SM))
                    .child(s.text(key).to_owned())
            };
            if d.layout.imposed() || d.layout.marks {
                body = body.child(note("print.composedNote"));
            }
            let narrow = window.viewport_size().width < pad(760.);
            let mut preview = div()
                .flex()
                .flex_col()
                .when(!narrow, |el| el.flex_1())
                .when(narrow, |el| el.flex_none().w_full())
                .min_w_0()
                .gap(pad(tokens::SPACE_MD));
            let height = pad(if narrow { 125. } else { 300. })
                .min((window.viewport_size().height - pad(400.)).max(pad(96.)));
            let mut canvas = div()
                .h(height)
                .w_full()
                .flex()
                .items_center()
                .justify_center();
            if d.retry_preview() {
                let message = match d.picture.current() {
                    Some(Err(error)) => s.text(error).to_owned(),
                    _ => s.text("print.previewFailed").to_owned(),
                };
                let retry = d.caption(Row::Retry, &s);
                canvas = canvas
                    .flex_col()
                    .gap(pad(tokens::SPACE_3XL))
                    .child(
                        div()
                            .id("pdf-preview-error")
                            .message(Voice::Alert, message.clone())
                            .child(message),
                    )
                    .child(
                        Button::outline("pdf-preview-retry", retry, theme, scale)
                            .hosted(active_row == Some(Row::Retry))
                            .on_click(cx.listener(|v, _: &ClickEvent, w, cx| {
                                v.choose_row(Row::Retry, 1, w, cx)
                            })),
                    );
            } else if let Some(Ok((_, _, size, Some(image)))) = d.picture.shown() {
                let width = if narrow {
                    window.viewport_size().width - pad(115.)
                } else {
                    pad(455.).min(window.viewport_size().width - pad(515.))
                };
                let ratio = (size[0] / size[1]) as f32;
                let h = height.min(width / ratio);
                canvas = canvas
                    .opacity(if ready && !d.picture.is_waiting() {
                        1.
                    } else {
                        0.35
                    })
                    .child(
                        div()
                            .h(h)
                            .w(h * ratio)
                            .border_1()
                            .border_color(theme.border)
                            .shadow_sm()
                            .child(
                                gpui::img(image.clone())
                                    .size_full()
                                    .object_fit(gpui::ObjectFit::Contain),
                            ),
                    );
            }
            preview = preview.child(canvas);
            let total = d.sheets();
            let page = s
                .text(if d.layout.print.layout == ViewMode::Single {
                    "scanCleanup.preview.page"
                } else {
                    "print.sheet"
                })
                .replace("{page}", &d.sheet.to_string())
                .replace("{total}", &total.to_string());
            preview = preview.items_center().child(
                div()
                    .flex()
                    .items_center()
                    .gap(pad(tokens::SPACE_MD))
                    .child(nav(Row::Previous, d.sheet == 1))
                    .child(page)
                    .child(nav(Row::Next, d.sheet == total)),
            );
            match d.picture.current() {
                Some(Ok((_, pages, size, Some(_)))) => {
                    let source = if let [left, right] = pages.as_slice() {
                        s.text("print.sourcePages")
                            .replace("{left}", &left.to_string())
                            .replace("{right}", &right.to_string())
                    } else {
                        s.text("common.pdfPage")
                            .replace("{page}", &pages[0].to_string())
                    };
                    let mm = |pt: f64| s.format_decimal(pt * 25.4 / 72., 1);
                    preview = preview.child(div().text_color(theme.muted).child(format!(
                        "{source} · {} × {} mm",
                        mm(size[0]),
                        mm(size[1])
                    )));
                }
                _ if blocked => preview = preview.child(s.text("print.planFailed").to_owned()),
                None if d.picture.is_waiting() => {
                    preview = preview.child(s.text("common.loading").to_owned())
                }
                _ => {}
            }
            div()
                .flex_none()
                .when(!narrow, |el| el.min_h(pad(420.)))
                .flex()
                .gap(pad(tokens::SPACE_12XL))
                .when(narrow, |el| el.flex_col())
                .child(body.when(!narrow, |el| el.w(pad(370.))))
                .child(preview)
                .into_any_element()
        } else {
            body.into_any_element()
        };

        // The footer cursor follows the existing output keyboard order.
        let cancel_label = d.caption(Row::Cancel, &s);
        let apply_label = d.caption(Row::Apply, &s);
        let printable = pdf && !d.layout.combine;
        let footer_selected = match active_row {
            Some(Row::PrintLayout) => Some(0),
            Some(Row::Cancel) => Some(usize::from(printable)),
            Some(Row::Apply) => Some(1 + usize::from(printable)),
            _ => None,
        };
        let target_width = if pdf {
            940.
        } else if print {
            tokens::PRINT_DIALOG_MAX_WIDTH
        } else {
            tokens::MODAL_MAX_WIDTH
        };
        let dismiss = cx.entity();
        let cancel = cx.entity();
        let apply = cx.entity();
        let on_cancel = move |window: &mut Window, cx: &mut App| {
            cancel.update(cx, |viewer, cx| {
                viewer.choose_row(Row::Cancel, 1, window, cx)
            })
        };
        let may_apply = can_apply && (!pdf || ready);
        let apply = Press::task(may_apply, move |window, cx| {
            apply.update(cx, |viewer, cx| {
                viewer.choose_row(Row::Apply, 1, window, cx)
            })
        });
        let apply = ui::DialogButton::with(ButtonLook::Primary, apply_label, apply);
        let mut modal = ui::Dialog::new(&dialog.focus, title)
            .width(target_width)
            .keyboard(false)
            .body_scroll(&dialog.scroll)
            .selected(footer_selected)
            .close_ring(active_row == Some(Row::Close))
            .on_dismiss(s.text("common.close").to_owned(), move |window, cx| {
                dismiss.update(cx, |viewer, cx| viewer.dismiss(window, cx))
            });
        if printable {
            let viewer = cx.entity();
            modal = modal.button(
                ui::DialogButton::with(
                    ButtonLook::Outline,
                    d.caption(Row::PrintLayout, &s),
                    Press::task(may_apply, move |w, cx| {
                        viewer.update(cx, |v, cx| v.choose_row(Row::PrintLayout, 1, w, cx))
                    }),
                )
                .leading(),
            );
        }
        modal
            .button(ui::DialogButton::ghost(cancel_label, on_cancel))
            .button(if print {
                apply.icon("ph:printer")
            } else {
                apply
            })
            .child(body)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_selection_accepts_reversed_dotdot_en_em_dashes_and_rejects_out_of_bounds() {
        assert_eq!(
            typed_pages(" 7, 2–4, 5—3, 1..2, 2 ", 8),
            Some(vec![1, 2, 3, 4, 5, 7])
        );
        assert_eq!(typed_pages("5-2", 8), Some(vec![2, 3, 4, 5]));
        assert_eq!(typed_pages("2..5", 8), Some(vec![2, 3, 4, 5]));
        assert_eq!(typed_pages("2—4", 8), Some(vec![2, 3, 4]));
        assert_eq!(typed_pages("1,", 8), Some(vec![1]));
        for bad in ["", "   ", "0", "4, 9", "2--3", "1-999999999999999999999999"] {
            assert!(typed_pages(bad, 8).is_none(), "{bad}");
        }
        assert!(typed_pages("1 2", 20).is_none());
        assert!(typed_pages("1-100001", 100_001).is_none());
    }

    #[test]
    fn print_summary_counts_selected_pages_and_matches_stable_locales() {
        let en = Strings::default();
        let single = Print {
            layout: ViewMode::Single,
            ..Default::default()
        };
        assert_eq!(
            print_summary(&en, single, 1),
            "Printing 1 page with Single pages and Auto orientation."
        );
        let facing = Print {
            layout: ViewMode::FacingFirstSingle,
            orientation: Orientation::Landscape,
            ..Default::default()
        };
        assert_eq!(
            print_summary(&en, facing, 5),
            "Printing 5 pages with Facing with first page single and Landscape orientation."
        );
    }

    #[gpui::test]
    fn selecting_facing_pages_locks_marks_until_original_single_returns(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("pdf-settings", cx);
        cx.update(|w, cx| view.update(cx, |v, cx| v.open_output(Action::ExportPdf, w, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("tab tab tab enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("select-listbox").is_some());
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        let forced = |expected: bool, cx: &App| {
            let Panel::Output(d) = &view.read(cx).controls.dialog.as_ref().unwrap().panel else {
                panic!("missing export")
            };
            let marks = d.selects.iter().find(|f| f.row == Row::Marks).unwrap();
            assert!(marks.field.read(cx).selected() == Some(&Setting::Marks(expected)));
            assert_eq!(d.rows().contains(&Row::Marks), !expected);
            assert_eq!(d.rows().contains(&Row::Order), expected);
        };
        cx.read(|cx| forced(true, cx));
        cx.simulate_keystrokes("left");
        cx.run_until_parked();
        cx.read(|cx| forced(false, cx));
        for expected in [true, false] {
            view.update_in(cx, |v, w, cx| v.choose_row(Row::Marks, 1, w, cx));
            cx.run_until_parked();
            view.update_in(cx, |v, _, _| {
                let d = v.output_dialog_mut().unwrap();
                assert_eq!(d.layout.marks, expected);
                assert!(d.rows().contains(&Row::Marks));
            });
        }
    }

    fn ready_export(v: &mut Viewer, w: &mut Window, cx: &mut Context<Viewer>) {
        v.open_output(Action::ExportPdf, w, cx);
        let revision = v.pdf_revision(cx);
        let d = v.output_dialog_mut().unwrap();
        let pages = d.pages(cx).unwrap();
        d.picture.set_ready(
            d.request(revision, pages),
            Ok((1, vec![1], [612., 792.], None)),
        );
    }

    fn click_pdf_save<'a>(
        name: &str,
        existing: bool,
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        std::path::PathBuf,
        Entity<Viewer>,
        &'a mut gpui::VisualTestContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab(name, cx);
        let target = dir.join("chosen.pdf");
        if existing {
            std::fs::write(&target, b"original").unwrap();
        }
        view.update_in(cx, |v, w, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir.join("profile")).unwrap());
            ready_export(v, w, cx);
        });
        cx.run_until_parked();
        let save = cx.debug_bounds("dialog-button-2").unwrap();
        cx.simulate_click(save.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path());
        (target, view, cx)
    }

    #[gpui::test]
    fn a_linked_page_change_explains_why_the_pdf_was_not_written(cx: &mut gpui::TestAppContext) {
        let (target, view, cx) = click_pdf_save("export-reordered", true, cx);
        view.update_in(cx, |v, _, cx| {
            v.shared().unwrap().update(cx, |doc, _| doc.generation += 1);
        });
        cx.simulate_new_path_selection(|_| Some(target.clone()));
        cx.run_until_parked();
        cx.read(|cx| {
            let v = view.read(cx);
            let toast = v.export_toast("t", &view, cx).unwrap();
            assert_eq!(
                toast.title.as_ref(),
                cx.global::<Settings>()
                    .active
                    .strings
                    .text("errors.export.documentChanged")
            );
            assert!(v.accepts_input());
        });
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        let _ = std::fs::remove_dir_all(target.parent().unwrap());
    }

    #[gpui::test]
    fn a_silent_export_destination_names_the_file_and_preserves_it(cx: &mut gpui::TestAppContext) {
        use crate::store::reach::drills;
        let (target, view, cx) = click_pdf_save("export-unresponsive", true, cx);
        let drive = drills::Dead::in_reads(&target);
        cx.simulate_new_path_selection(|_| Some(target.clone()));
        cx.run_until_parked();
        cx.read(|cx| {
            let v = view.read(cx);
            let toast = v.export_toast("t", &view, cx).unwrap();
            assert!(
                toast.title.contains("chosen.pdf") && toast.title.contains("does not answer"),
                "{}",
                toast.title
            );
            assert!(!v.exporting());
        });
        assert!(cx.debug_bounds("dialog-button-2").is_some());
        drive.answer();
        drills::next_start(&target);
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        let _ = std::fs::remove_dir_all(target.parent().unwrap());
    }

    // The native dialog has answered but its drive hasn't. Use a held folder
    // so clicks go through the real modal while destination approval waits.
    fn pending_destination<'a>(
        name: &str,
        existing: bool,
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        std::path::PathBuf,
        Entity<Viewer>,
        &'a mut gpui::VisualTestContext,
        crate::jobs::files::testing::Guard,
    ) {
        let (target, view, cx) = click_pdf_save(name, existing, cx);
        let mut drive =
            crate::jobs::files::testing::Guard::new(2, std::time::Duration::from_secs(3600));
        drive.hold(target.with_file_name("other.pdf"));
        cx.simulate_new_path_selection(|_| Some(target.clone()));
        cx.run_until_parked();
        assert_eq!(drive.waiting_count(), 1);
        (target, view, cx, drive)
    }

    #[gpui::test]
    fn a_pending_pdf_save_cannot_be_replaced_by_print(cx: &mut gpui::TestAppContext) {
        let (target, view, cx, mut drive) = pending_destination("save-before-print", true, cx);
        // This is Print this layout in the original window, Cancel during the save.
        let first = cx.debug_bounds("dialog-button-0").unwrap();
        cx.simulate_click(first.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("dialog-button-2").is_some(),
            "return to the export settings"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).accepts_input()));
        use crate::workspace::close::{Confirmations, Decision, Scope};
        let decision = view.update_in(cx, |v, w, cx| {
            v.may_close(Scope::Quit, false, &Confirmations::default(), w, cx)
        });
        assert_eq!(decision, Decision::Ready);
        drive.release();
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        let _ = std::fs::remove_dir_all(target.parent().unwrap());
    }

    #[gpui::test]
    fn cancel_withdraws_pdf_replacement_before_the_drive_answers(cx: &mut gpui::TestAppContext) {
        let (target, view, cx, mut drive) = pending_destination("cancel-before-replace", true, cx);
        let cancel = cx
            .debug_bounds("dialog-button-1")
            .or_else(|| cx.debug_bounds("dialog-button-0"))
            .unwrap();
        cx.simulate_click(cancel.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            drive.waiting_count(),
            0,
            "cancel must withdraw the save immediately"
        );
        drive.release();
        cx.run_until_parked();
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert!(!cx.read(|cx| view.read(cx).exporting()));
        assert!(cx.debug_bounds("dialog-button-2").is_some());
        let _ = std::fs::remove_dir_all(target.parent().unwrap());
    }

    #[gpui::test]
    fn escape_withdraws_a_new_pdf_before_the_drive_answers(cx: &mut gpui::TestAppContext) {
        let (target, view, cx, mut drive) = pending_destination("escape-before-create", false, cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(drive.waiting_count(), 0);
        assert!(!cx.read(|cx| view.read(cx).exporting()));
        assert!(cx.debug_bounds("dialog-button-2").is_some());
        drive.release();
        cx.run_until_parked();
        assert!(!target.exists());
        let _ = std::fs::remove_dir_all(target.parent().unwrap());
    }

    #[gpui::test]
    fn pdf_export_asks_before_a_decrypted_copy(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("copy-protection", cx);
        view.update_in(cx, |v, w, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir.join("profile")).unwrap());
            v.shared()
                .unwrap()
                .update(cx, |doc, _| doc.protected = true);
            ready_export(v, w, cx);
            v.choose_row(Row::Apply, 1, w, cx);
            assert_eq!(
                v.unprotected_rows(),
                ["dont-show:false", "cancel", "continue", "close"]
            );
            let active = cx.focus_handle();
            v.reconcile_visibility(false, cx);
            w.focus(&active, cx);
            v.activate_row(1, w, cx);
            assert!(active.is_focused(w));
            assert!(v.output_dialog_mut().is_some());
        });
        assert!(!cx.did_prompt_for_new_path());
    }

    #[gpui::test]
    fn pdf_export_refuses_an_edit_made_in_another_pane(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("copy-revision", cx);
        view.update_in(cx, |v, w, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir.join("profile")).unwrap());
            ready_export(v, w, cx);
            v.shared().unwrap().update(cx, |doc, cx| {
                let mut edits = doc.edits.clone().unwrap();
                edits
                    .create(
                        crate::history::annotations::Kind::TextBox,
                        0,
                        serde_json::json!({"contents":"new"}),
                    )
                    .unwrap();
                assert!(doc.set_edits("linked", edits, cx));
            });
            v.choose_row(Row::Apply, 1, w, cx);
        });
        assert!(!cx.did_prompt_for_new_path());
        cx.run_until_parked();
        view.update_in(cx, |v, _, _| {
            assert!(v.output_dialog_mut().unwrap().picture.is_waiting())
        });
    }

    #[gpui::test]
    fn pdf_export_refused_print_keeps_the_draft(cx: &mut gpui::TestAppContext) {
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("copy-admission", cx);
        view.update_in(cx, |v, w, cx| {
            ready_export(v, w, cx);
            v.shared().unwrap().update(cx, |doc, _| doc.generation += 1);
            v.choose_row(Row::PrintLayout, 1, w, cx);
            assert!(v.output_dialog_mut().is_some());
        });
    }

    #[gpui::test]
    fn pdf_export_busy_source_offers_retry_and_close_discards_the_attempt(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("busy-export", cx);
        view.update_in(cx, |v, w, cx| {
            v.open_output(Action::ExportPdf, w, cx);
            v.shared().unwrap().update(cx, |doc, _| doc.saving = true);
        });
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(300));
        cx.run_until_parked();
        view.update_in(cx, |v, w, cx| {
            assert!(v.output_dialog_mut().unwrap().retry_preview());
            v.shared().unwrap().update(cx, |doc, _| doc.saving = false);
            v.choose_row(Row::Retry, 1, w, cx);
            assert!(v.output_dialog_mut().unwrap().picture.is_waiting());
            let attempt = v.suspend_pdf(None, w, cx);
            v.close_document(false, cx);
            v.finish_pdf(attempt, true, w, cx);
            assert!(v.output_dialog_mut().is_none());
            assert!(v.controls.parked.pdf.is_none());
        });
    }

    #[gpui::test]
    fn cached_estimates_follow_selected_page_dpi(cx: &mut gpui::TestAppContext) {
        let _djvu_guard = TEST_DJVU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("pdf-dpi", cx);
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                v.open_output(Action::ConvertDjvu, w, cx);
                let d = v.output_dialog_mut().unwrap();
                d.total = 2;
                d.djvu_info.set_ready(
                    1,
                    Ok(DjvuConvertInfo {
                        source_dpi: 72,
                        page_count: 2,
                        has_bookmarks: false,
                        page_sizes: Some(
                            [72, 300]
                                .map(|dpi| PageMetric {
                                    width: 512,
                                    height: 512,
                                    dpi,
                                })
                                .to_vec(),
                        ),
                    }),
                );
                d.djvu_estimates.set_ready(
                    1,
                    vec![SizeEstimate {
                        subsample: 2,
                        estimated_bytes: 1000,
                        bytes_per_page: 500.,
                    }],
                );
                let s = &cx.global::<Settings>().active.strings;
                for (scope, current, expected) in [
                    (Row::Current, 1, "36"),
                    (Row::Current, 2, "150"),
                    (Row::All, 2, "36–150"),
                ] {
                    d.scope = scope;
                    d.current = current;
                    let sub = d.djvu_estimates_slice()[0].subsample;
                    assert_eq!(
                        dpi_label(s, d.djvu_dpi_range(cx).unwrap(), sub),
                        format!("{expected} {}", s.text("common.unitDpi"))
                    );
                }
                assert!(
                    s.text(Conversion::CompactBalanced.description())
                        .contains("searchable text")
                );
                assert!(
                    s.text(Conversion::CompactSmall.description())
                        .contains("each page")
                );
                assert!(s.text("djvu.convertDialog.jpegHint").contains("JPEG"));
            })
        });
    }

    #[gpui::test]
    fn omissions_stay_visible_and_reversible_across_scopes(cx: &mut gpui::TestAppContext) {
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("pdf-omissions", cx);
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                v.open_output(Action::ExportPdf, w, cx);
                v.output_dialog_mut().unwrap().extras = (true, true);
                for setting in [Row::Metadata, Row::Attachments] {
                    v.choose_row(Row::Range, 1, w, cx);
                    v.choose_row(setting, 1, w, cx);
                    v.choose_row(Row::All, 1, w, cx);
                    let d = v.output_dialog_mut().unwrap();
                    assert!(d.rows().contains(&setting));
                    assert_ne!(d.layout.extras, Default::default());
                    v.choose_row(setting, 1, w, cx);
                    v.choose_row(Row::Range, 1, w, cx);
                    assert_eq!(
                        v.output_dialog_mut().unwrap().layout.extras,
                        Default::default()
                    );
                }
            })
        });
    }

    #[gpui::test]
    fn failed_first_sheet_has_independent_retry_and_next(cx: &mut gpui::TestAppContext) {
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("pdf-failed-sheet", cx);
        view.update_in(cx, |v, w, cx| {
            v.open_output(Action::ExportPdf, w, cx);
            let revision = v.pdf_revision(cx);
            let d = v.output_dialog_mut().unwrap();
            d.total = 2;
            d.scope = Row::All;
            let first = d.request(revision, vec![1, 2]);
            d.picture
                .set_ready(first.clone(), Err("print.previewFailed"));
            v.choose_row(Row::Retry, 1, w, cx);
            let d = v.output_dialog_mut().unwrap();
            assert_eq!(d.picture.wanted_key().unwrap().sheet, 1);
            d.picture.set_ready(first, Err("print.previewFailed"));
            v.choose_row(Row::Next, 1, w, cx);
            let d = v.output_dialog_mut().unwrap();
            let second = d.picture.wanted_key().unwrap().clone();
            assert_eq!(second.sheet, 2);
            d.picture
                .set_ready(second.clone(), Err("print.previewFailed"));
            v.choose_row(Row::Retry, 1, w, cx);
            let d = v.output_dialog_mut().unwrap();
            assert_eq!(d.picture.wanted_key().unwrap().sheet, 2);
            let image = super::super::optimize::image_of(image::RgbaImage::new(2, 2));
            d.picture
                .set_ready(second, Ok((2, vec![2], [100., 200.], Some(image))));
            assert!(!d.rows().contains(&Row::Retry));
            v.choose_row(Row::Previous, 1, w, cx);
            assert_eq!(v.output_dialog_mut().unwrap().sheet, 1);
        });
    }

    #[gpui::test]
    fn hiding_with_the_picker_open_keeps_the_clicked_input_until_cancel(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("picker-preview", cx);
        let path = view.update_in(cx, |v, w, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir.join("profile")).unwrap());
            ready_export(v, w, cx);
            let source = v.output_source(cx).unwrap();
            let path = v
                .output_dialog_mut()
                .unwrap()
                .frozen
                .1
                .read(source, &Stop::default())
                .unwrap()
                .1
                .preview_path_for_test();
            v.choose_row(Row::Apply, 1, w, cx);
            v.reconcile_visibility(false, cx);
            path
        });
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path());
        crate::jobs::cleanup_done();
        assert!(path.exists(), "hiding lost the clicked input");
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        crate::jobs::cleanup_done();
        assert!(!path.exists());
    }

    #[gpui::test]
    fn save_opens_immediately_and_hiding_cancels_the_pending_preview(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("pdf-immediate", cx);
        view.update_in(cx, |v, w, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir.join("profile")).unwrap());
            v.open_output(Action::ExportPdf, w, cx);
            assert!(v.output_dialog_mut().unwrap().picture.is_waiting());
            v.reconcile_visibility(false, cx);
            assert!(!v.output_dialog_mut().unwrap().picture.is_waiting());
            v.reconcile_visibility(true, cx);
            assert!(v.output_dialog_mut().unwrap().picture.is_waiting());
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| None);
    }

    #[gpui::test]
    fn save_requires_admission_but_not_a_preview_image(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("pdf-preview", cx);
        let store = crate::store::Store::open(&dir.join("profile")).unwrap();
        cx.update(|_, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store = Some(store);
        });
        cx.update(|w, cx| view.update(cx, |v, cx| v.open_output(Action::ExportPdf, w, cx)));
        for (result, allowed) in [
            (Err("print.planFailed"), false),
            (Err("errors.export.documentChanged"), false),
            (Err("print.previewFailed"), true),
            (Ok((1, vec![1], [612., 792.], None)), true),
        ] {
            view.update(cx, |v, cx| {
                let revision = v.pdf_revision(cx);
                let d = v.output_dialog_mut().unwrap();
                let pages = d.pages(cx).unwrap();
                d.picture.set_ready(d.request(revision, pages), result);
                cx.notify();
            });
            cx.run_until_parked();
            let save = cx.debug_bounds("dialog-button-2").unwrap();
            cx.simulate_click(save.center(), gpui::Modifiers::none());
            cx.run_until_parked();
            assert_eq!(cx.did_prompt_for_new_path(), allowed);
            if allowed {
                cx.simulate_new_path_selection(|_| None);
                cx.run_until_parked();
            }
        }
    }

    #[gpui::test]
    fn combine_starts_ready_and_only_it_offers_one_page_above_the_other(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-pages", cx);
        // Export starts at the first of two orders, Combine at the second of three.
        for (action, steps) in [(Action::ExportPdf, 2), (Action::CombinePages, 1)] {
            cx.update(|w, cx| {
                view.update(cx, |v, cx| {
                    v.view_mode = ViewMode::FacingFirstSingle;
                    v.right_to_left = Some(true);
                    v.rail.selection.set([1]);
                    v.open_output(action, w, cx);
                    let d = v.output_dialog_mut().unwrap();
                    let order = d.selects.iter().find(|f| f.row == Row::Order).unwrap();
                    order.field.update(cx, |f, cx| f.cycle(steps, w, cx));
                })
            });
            cx.run_until_parked();
            view.update_in(cx, |v, w, cx| {
                let d = v.output_dialog_mut().unwrap();
                if action == Action::ExportPdf {
                    assert!(d.layout.direction != Direction::Ttb);
                    return v.dismiss(w, cx);
                }
                assert_eq!(
                    d.ids(),
                    "Close All Selected Range Order FirstSingle Previous Next Cancel Apply"
                        .split(' ')
                        .collect::<Vec<_>>()
                );
                assert!(d.scope == Row::All && d.layout.direction == Direction::Ttb);
                assert!(d.layout.print.layout == ViewMode::FacingFirstSingle);
                v.choose_row(Row::FirstSingle, 1, w, cx);
                let d = v.output_dialog_mut().unwrap();
                assert!(d.layout.print.layout == ViewMode::Facing);
                v.dismiss(w, cx);
                v.rail.selection.set([1, 3]);
                v.open_output(action, w, cx);
                assert!(v.output_dialog_mut().unwrap().scope == Row::Selected);
            });
        }
    }

    #[gpui::test]
    fn split_takes_every_double_page_and_leaves_the_single_ones(cx: &mut gpui::TestAppContext) {
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("split-pages", cx);
        view.update_in(cx, |v, w, cx| {
            // Only the second page is wider than tall as shown.
            let pages = &mut v.document.as_mut().unwrap().pages;
            pages[1].view_box = [0., 0., 300., 200.];
            pages[2].view_box = [0., 0., 300., 200.];
            pages[2].rotation = 90;
            for page in [0, 3] {
                pages[page].view_box = [0., 0., 200., 300.];
            }
            v.rail.selection.set([1]);
            v.open_output(Action::SplitPages, w, cx);
            let d = v.output_dialog_mut().unwrap();
            assert_eq!(
                d.ids(),
                "Close All Current Selected Range Order CleanUpScan Cancel Apply"
                    .split(' ')
                    .collect::<Vec<_>>()
            );
            let s = Strings::default();
            assert!(d.scope == Row::All);
            assert_eq!(d.pages(cx), Some(vec![2]));
            v.dismiss(w, cx);
            v.rail.selection.set([1, 3]);
            v.open_output(Action::SplitPages, w, cx);
            let d = v.output_dialog_mut().unwrap();
            assert!(d.scope == Row::Selected);
            assert_eq!(d.pages(cx), Some(vec![1, 3]));
            d.scope = Row::All;
            assert!(d.export_summary(&s, cx).starts_with("1 of 4"));
            d.sizes[1] = (200., 300.);
            assert_eq!(d.export_summary(&s, cx), s.text("print.splitNone"));
            // Enter does no more than the button, which is off.
            v.choose_row(Row::Apply, 1, w, cx);
            let d = v.output_dialog_mut().unwrap();
            let order = d.selects[0].field.clone();
            order.update(cx, |f, cx| f.cycle(2, w, cx));
        });
        cx.run_until_parked();
        view.update_in(cx, |v, _, cx| {
            let d = v.output_dialog_mut().unwrap();
            assert!(d.layout.direction == Direction::Ttb);
            assert_eq!(d.pages(cx), Some(vec![1, 2, 3, 4]));
        });
    }

    #[gpui::test]
    fn pdf_export_returns_to_the_same_range_and_layout(cx: &mut gpui::TestAppContext) {
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("pdf-layout", cx);
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                v.open_output(Action::ExportPdf, w, cx);
                v.choose_row(Row::Range, 1, w, cx);
            })
        });
        cx.simulate_input("1");
        cx.simulate_keystrokes("tab right");
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                let attempt = v.suspend_pdf(None, w, cx);
                v.finish_pdf(None, true, w, cx);
                assert!(v.output_dialog_mut().is_none());
                let active = cx.focus_handle();
                v.reconcile_visibility(false, cx);
                w.focus(&active, cx);
                v.finish_pdf(attempt, true, w, cx);
                assert!(active.is_focused(w));
                v.reconcile_visibility(true, cx);
                w.focus(&v.focus_handle(cx), cx);
                assert!(v.controls.dialog.as_ref().unwrap().focus.is_focused(w));
                let d = v.output_dialog_mut().expect("restored PDF draft");
                assert_eq!(d.pages(cx), Some(vec![1]));
                assert!(d.layout.print.layout == ViewMode::Facing);
            })
        });
        cx.simulate_keystrokes("escape");
        cx.read(|cx| assert!(view.read(cx).controls.dialog.is_none()));
    }

    #[gpui::test]
    fn print_range_is_present_before_selection_and_keeps_the_choices_still(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{Modifiers, size};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("print-range", cx);
        cx.simulate_resize(size(px(1024.), px(684.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::Reader(Command::Print), window, cx)
            });
        });
        cx.run_until_parked();
        let field = cx
            .debug_bounds("scope-range")
            .expect("range field below All pages");
        let radio = cx.debug_bounds("output-row-0-indicator").unwrap();
        let choices = cx.debug_bounds("print-layout-option-0").unwrap();
        let orientation = cx.debug_bounds("print-orientation-option-0").unwrap();
        assert_eq!(field.size, size(px(288.), px(32.)));
        assert_eq!(field.left(), radio.right() + px(8.));
        assert_eq!(orientation.left() - choices.right(), px(16.));
        assert_eq!(choices.top(), orientation.top());

        cx.simulate_click(field.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_input("9");
        cx.run_until_parked();
        assert!(cx.debug_bounds("output-error").is_none());
        assert!(cx.debug_bounds("print-summary").is_some());
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("output-error").is_some(),
            "invalid range after blur"
        );
        cx.simulate_click(field.center(), Modifiers::none());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("output-error").is_some(),
            "invalid submission"
        );

        assert_eq!(cx.debug_bounds("print-layout-option-0"), Some(choices));
        cx.simulate_keystrokes("backspace");
        cx.simulate_input("1");
        cx.run_until_parked();
        assert!(cx.debug_bounds("print-summary").is_some());
        // A press on the grey choice at the end changes nothing.
        for id in [
            "print-scale-option-1",
            "print-layout-option-1",
            "print-orientation-option-2",
            "print-scale-option-0",
        ] {
            let bounds = cx.debug_bounds(id).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        }
        let check = |cx: &App, scope| {
            let dialog = view.read(cx).controls.dialog.as_ref().unwrap();
            let Panel::Output(output) = &dialog.panel else {
                panic!("print")
            };
            assert_eq!(output.scope, scope);
            assert!(matches!(
                output.target,
                Target::Print(Print {
                    layout: ViewMode::Facing,
                    orientation: Orientation::Landscape,
                    actual_size: true,
                })
            ));
            // Composed sheets have no actual size: the row is grey and out of the Tab order.
            assert!(!output.rows().contains(&Row::Scale));
            if scope == Row::Range {
                assert_eq!(output.pages(cx), Some(vec![1]));
            }
        };
        cx.read(|cx| check(cx, Row::Range));
        cx.simulate_click(radio.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| check(cx, Row::All));
        assert_eq!(cx.debug_bounds("scope-range"), Some(field));
        assert_eq!(cx.debug_bounds("print-layout-option-0"), Some(choices));

        // AccessKit can focus the input without dispatching a pointer event.
        cx.update(|window, cx| {
            let dialog = view.read(cx).controls.dialog.as_ref().unwrap();
            let Panel::Output(output) = &dialog.panel else {
                panic!("print")
            };
            window.focus(&output.field.focus_handle(cx), cx);
        });
        cx.run_until_parked();
        cx.read(|cx| check(cx, Row::Range));

        // Tab leaves the range field and comes back to it from either side.
        for (away, back) in [("tab", "shift-tab"), ("shift-tab", "tab")] {
            for (keys, on_field) in [(away, false), (back, true)] {
                cx.simulate_keystrokes(keys);
                cx.run_until_parked();
                let focused = cx.update(|window, cx| {
                    let dialog = view.read(cx).controls.dialog.as_ref().unwrap();
                    let Panel::Output(output) = &dialog.panel else {
                        panic!("print")
                    };
                    output.field.focus_handle(cx).is_focused(window)
                });
                assert_eq!(focused, on_field, "{keys}");
            }
        }

        // Tab follows the dialog cursor without changing either selected option.
        for id in ["print-layout-option-1", "print-orientation-option-2"] {
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
            let active = cx.debug_bounds(id).unwrap();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let scale = window.scale_factor();
                assert!(
                    window.painted_quads().iter().any(|quad| {
                        quad.bounds == active.scale(scale)
                            && quad.border_widths
                                == gpui::Edges::all(gpui::ScaledPixels(2. * scale))
                    }),
                    "missing keyboard outline on {id}"
                );
            });
            cx.read(|cx| check(cx, Row::Range));
        }

        cx.simulate_resize(size(px(480.), px(800.)));
        cx.run_until_parked();
        let last_layout = cx.debug_bounds("print-layout-option-2").unwrap();
        let first_orientation = cx.debug_bounds("print-orientation-option-0").unwrap();
        assert_eq!(first_orientation.left(), last_layout.left());
        assert!(first_orientation.top() > last_layout.bottom());
        let scale = cx.debug_bounds("print-scale-option-1").unwrap();
        assert_eq!(scale.left(), last_layout.left());
        let cancel = cx.debug_bounds("dialog-button-0").unwrap();
        cx.simulate_click(cancel.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| assert!(view.read(cx).controls.dialog.is_none()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn print_scale_row_stays_grey_in_place_when_system_dialog_decides(
        cx: &mut gpui::TestAppContext,
    ) {
        struct ResetPrintProbe;
        impl Drop for ResetPrintProbe {
            fn drop(&mut self) {
                *TEST_PRINT_QUEUES_PROBE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
        let _probe_guard = TEST_PRINT_QUEUES_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _reset = ResetPrintProbe;

        let install_probe = || {
            let (tx, rx) =
                futures::channel::oneshot::channel::<Result<Vec<String>, crate::engine::Error>>();
            let rx = std::sync::Mutex::new(Some(rx));
            let captured_stop = std::sync::Arc::new(std::sync::Mutex::new(None::<Stop>));
            let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let stop_slot = captured_stop.clone();
            let call_count = calls.clone();
            *TEST_PRINT_QUEUES_PROBE
                .lock()
                .unwrap_or_else(|e| e.into_inner()) =
                Some(std::sync::Arc::new(move |stop, executor| {
                    call_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    *stop_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(stop);
                    let rx = rx.lock().unwrap_or_else(|e| e.into_inner()).take();
                    executor.spawn(async move {
                        match rx {
                            Some(rx) => rx.await.unwrap_or_else(|_| {
                                Err(crate::engine::Error::new("cancelled", "cancelled"))
                            }),
                            None => Err(crate::engine::Error::new("cancelled", "cancelled")),
                        }
                    })
                }));
            (tx, captured_stop, calls)
        };

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("print-scale-system", cx);
        cx.update(|_, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir.join("profile")).unwrap());
        });

        // 1. Real probe lifecycle: while Pending, Scale stays grey in place; once CUPS queues
        // arrive, Scale activates and preserves selected row.
        let (cups_tx, cups_stop, cups_calls) = install_probe();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::Reader(Command::Print), window, cx)
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        assert_eq!(cups_calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert!(!cups_stop.lock().unwrap().as_ref().unwrap().stopped());
        cx.read(|cx| {
            let Panel::Output(output) = &view.read(cx).controls.dialog.as_ref().unwrap().panel
            else {
                panic!("print")
            };
            assert!(!output.rows().contains(&Row::Scale));
        });
        let actual_bounds = cx.debug_bounds("print-scale-option-1").unwrap();
        cx.simulate_click(actual_bounds.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let Panel::Output(output) = &view.read(cx).controls.dialog.as_ref().unwrap().panel
            else {
                panic!("print")
            };
            assert!(matches!(
                output.target,
                Target::Print(Print {
                    actual_size: false,
                    ..
                })
            ));
        });

        cups_tx.send(Ok(vec!["office".into()])).unwrap();
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let dialog = view.read(cx).controls.dialog.as_ref().unwrap();
            let Panel::Output(output) = &dialog.panel else {
                panic!("print")
            };
            assert!(output.rows().contains(&Row::Scale));
            assert_eq!(output.rows().get(dialog.selected).copied(), Some(Row::All));
        });
        let actual_bounds = cx.debug_bounds("print-scale-option-1").unwrap();
        cx.simulate_click(actual_bounds.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let Panel::Output(output) = &view.read(cx).controls.dialog.as_ref().unwrap().panel
            else {
                panic!("print")
            };
            assert!(matches!(
                output.target,
                Target::Print(Print {
                    actual_size: true,
                    ..
                })
            ));
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.choose_row(Row::Scale, 1, window, cx);
                viewer.dismiss(window, cx);
            });
        });

        // 2. System dialog decides (empty queue list from real probe): Scale stays rendered in
        // place, grey and disabled.
        let (portal_tx, _, _) = install_probe();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::Reader(Command::Print), window, cx)
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        portal_tx.send(Ok(Vec::new())).unwrap();
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let fit_bounds = cx.debug_bounds("print-scale-option-0").unwrap();
        assert!(cx.debug_bounds("print-scale-option-1").is_some());
        cx.simulate_click(fit_bounds.center(), Modifiers::none());
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.choose_row(Row::Scale, 1, window, cx);
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let Panel::Output(output) = &view.read(cx).controls.dialog.as_ref().unwrap().panel
            else {
                panic!("print")
            };
            assert!(!output.rows().contains(&Row::Scale));
            assert!(matches!(
                output.target,
                Target::Print(Print {
                    actual_size: false,
                    ..
                })
            ));
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.dismiss(window, cx));
        });

        // 3. Dismissing while a real Linux probe is pending cancels that probe.
        let (_cancel_tx, cancel_stop, _) = install_probe();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::Reader(Command::Print), window, cx);
            });
        });
        cx.run_until_parked();
        let cancel_stop = cancel_stop.lock().unwrap().clone().unwrap();
        assert!(!cancel_stop.stopped());
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.choose_row(Row::Cancel, 1, window, cx);
            });
        });
        assert!(cancel_stop.stopped());

        // 4. Applying via Row::Apply while a probe is pending keeps the probe alive across
        // dialog dismissal; cancelling the print stops the handed-off probe too.
        let (_apply_tx, apply_stop, _) = install_probe();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::Reader(Command::Print), window, cx);
            });
        });
        cx.run_until_parked();
        let apply_stop = apply_stop.lock().unwrap().clone().unwrap();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.choose_row(Row::Apply, 1, window, cx);
                assert!(viewer.controls.dialog.is_none());
                assert!(!apply_stop.stopped());
                viewer.cancel_export(cx);
                assert!(apply_stop.stopped());
            });
        });
        cx.run_until_parked();

        // 5. A handed-off probe completing late cannot populate a later Print dialog.
        let (stale_tx, _, _) = install_probe();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::Reader(Command::Print), window, cx);
            });
        });
        cx.run_until_parked();
        let handed_off = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let Panel::Output(output) = &mut viewer.controls.dialog.as_mut().unwrap().panel
                else {
                    panic!("print")
                };
                let queues = std::mem::replace(&mut output.print_queues, PrintQueues::Probe);
                viewer.dismiss(window, cx);
                queues
            })
        });
        let (second_tx, _, _) = install_probe();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::Reader(Command::Print), window, cx);
            });
        });
        cx.run_until_parked();
        stale_tx.send(Ok(vec!["stale".into()])).unwrap();
        cx.run_until_parked();
        cx.read(|cx| {
            let Panel::Output(output) = &view.read(cx).controls.dialog.as_ref().unwrap().panel
            else {
                panic!("print")
            };
            assert!(
                !output.rows().contains(&Row::Scale),
                "stale probe from earlier dialog must not populate a later Print dialog"
            );
        });
        second_tx.send(Ok(Vec::new())).unwrap();
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.dismiss(window, cx));
        });
        drop(handed_off);

        // 6. prepare_print awaits an in-flight probe directly into PrintConfirm without re-probing.
        let (handoff_tx, handoff_stop, handoff_calls) = install_probe();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::Reader(Command::Print), window, cx);
            });
        });
        cx.run_until_parked();
        let handoff_stop = handoff_stop.lock().unwrap().clone().unwrap();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let Panel::Output(output) = &mut viewer.controls.dialog.as_mut().unwrap().panel
                else {
                    panic!("print")
                };
                let queues = std::mem::replace(&mut output.print_queues, PrintQueues::Probe);
                let generation = viewer.shown_generation();
                viewer.dismiss(window, cx);
                viewer.prepare_print(vec![1], generation, queues, window, cx, |_, _, _, _| {
                    Ok(crate::output::Prepared::for_test(0, vec![]))
                });
            });
        });
        assert!(!handoff_stop.stopped());
        handoff_tx.send(Ok(vec!["office".into()])).unwrap();
        cx.run_until_parked();
        assert_eq!(handoff_calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(!viewer.exporting());
            assert!(matches!(
                viewer.controls.dialog.as_ref().map(|dialog| &dialog.panel),
                Some(Panel::PrintConfirm { queues, .. }) if queues == &["office"]
            ));
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.dismiss(window, cx));
        });

        // 7. A preparation error stops the abandoned probe without turning the failure into
        // user cancellation.
        let (_err_tx, err_stop, _) = install_probe();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::Reader(Command::Print), window, cx);
            });
        });
        cx.run_until_parked();
        let err_stop = err_stop.lock().unwrap().clone().unwrap();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let Panel::Output(output) = &mut viewer.controls.dialog.as_mut().unwrap().panel
                else {
                    panic!("print")
                };
                let queues = std::mem::replace(&mut output.print_queues, PrintQueues::Probe);
                let generation = viewer.shown_generation();
                viewer.dismiss(window, cx);
                viewer.prepare_print(vec![1], generation, queues, window, cx, |_, _, _, _| {
                    Err(crate::engine::Error::new("print", "prepare failed"))
                });
            });
        });
        cx.run_until_parked();
        assert!(err_stop.stopped());
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(!viewer.exporting());
            let toast = viewer
                .export_toast("tab-1", &view, cx)
                .expect("preparation error must report print.failed, not silent cancellation");
            assert_eq!(
                toast.title.as_ref(),
                cx.global::<Settings>().active.strings.text("print.failed")
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn print_dialog_starts_with_active_view_mode_and_docx_opens_scope_dialog(
        cx: &mut gpui::TestAppContext,
    ) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.view_mode = ViewMode::FacingFirstSingle;
            viewer.open_output(Action::Reader(Command::Print), window, cx);
            let Some(Dialog {
                panel: Panel::Output(dialog),
                ..
            }) = &viewer.controls.dialog
            else {
                panic!("print dialog should be open");
            };
            assert!(matches!(
                dialog.target,
                Target::Print(Print {
                    layout: ViewMode::FacingFirstSingle,
                    orientation: Orientation::Auto,
                    actual_size: false,
                })
            ));
            viewer.dismiss(window, cx);

            // DOCX opens the scope dialog when multiple pages are present (default fixture has >1 page).
            assert!(viewer.pages().len() > 1);
            viewer.open_output(Action::Reader(Command::ExportDocx), window, cx);
            assert!(matches!(
                viewer.controls.dialog,
                Some(Dialog {
                    panel: Panel::Output(ref d),
                    ..
                }) if matches!(d.target, Target::Docx)
            ));
            viewer.dismiss(window, cx);

            // On a 1-page document (matching Stable), DOCX skips the scope modal and goes
            // straight to the save picker.
            let store_dir = crate::store::testing::scratch("docx-single-page");
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&store_dir).unwrap());
            viewer.document.as_mut().unwrap().pages.truncate(1);
            viewer.open_output(Action::Reader(Command::ExportDocx), window, cx);
            assert!(
                viewer.controls.dialog.is_none(),
                "1-page DOCX export must not open a scope modal"
            );
            assert!(
                viewer.controls.picking(),
                "1-page DOCX export must go straight to the save picker"
            );
            viewer.controls.set_picker(false);
            let _ = std::fs::remove_dir_all(store_dir);
        });
    }

    /// The print, DOCX, and image export dialogs chose their pages by place. View B moves page 1
    /// to the end while they are open in view A, which reads the new bytes; Apply in A then refuses
    /// instead of printing or writing the pages that now sit at those places, and the dialog closes.
    #[gpui::test]
    fn print_and_export_refuse_pages_chosen_before_another_views_reorder(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::tab::tests::{linked, logged};
        let (linked, cx) = linked(cx, "output-stale");
        let (shared, a, log, dir) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            let (shared, a) = (linked.shared.clone(), linked.a.clone());
            (shared, a, linked.log.clone(), linked.dir.clone())
        });
        let mut moves = 0;
        for action in [
            Action::Reader(Command::Print),
            Action::ExportImages,
            Action::Reader(Command::ExportDocx),
        ] {
            cx.update(|window, cx| {
                a.update(cx, |viewer, cx| {
                    viewer.page = 2;
                    viewer.open_output(action, window, cx);
                    let Some(Dialog {
                        panel: Panel::Output(dialog),
                        ..
                    }) = &mut viewer.controls.dialog
                    else {
                        panic!("the dialog is open");
                    };
                    dialog.scope = Row::Current;
                })
            });
            let moved = crate::history::pages::PageMap::move_pages(4, &[0], 4).unwrap();
            cx.update(|_, cx| shared.update(cx, |shared, cx| shared.commit_moved(moved, cx)));
            cx.run_until_parked();
            moves += 1;
            assert_eq!(logged(&log, "tab-a", "reopened").len(), moves);
            cx.update(|window, cx| {
                a.update(cx, |viewer, cx| {
                    assert!(viewer.controls.dialog.is_some(), "the dialog stayed open");
                    viewer.choose_row(Row::Apply, 1, window, cx);
                    assert!(viewer.controls.dialog.is_none(), "Apply closes it");
                    assert!(!viewer.controls.picking(), "no file is asked for");
                    assert!(!viewer.exporting(), "nothing is printed");
                })
            });
            assert_eq!(logged(&log, "tab-a", "pages-changed-refused").len(), moves);
        }
        assert!(logged(&log, "tab-a", "print-started").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn export_range_field_is_always_there_and_nothing_below_it_moves(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{Modifiers, size};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("export-range", cx);
        cx.simulate_resize(size(px(1024.), px(684.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::ExportImages, window, cx)
            });
        });
        cx.run_until_parked();
        let field = cx.debug_bounds("scope-range").expect("field before Range");
        let cancel = cx.debug_bounds("dialog-button-0").unwrap();
        cx.simulate_click(field.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_input("9");
        cx.run_until_parked();
        assert!(cx.debug_bounds("output-error").is_some(), "invalid page");
        assert_eq!(cx.debug_bounds("scope-range"), Some(field));
        assert_eq!(cx.debug_bounds("dialog-button-0"), Some(cancel));
        // A press on disabled Apply keeps the dialog and its error.
        let apply = cx.debug_bounds("dialog-button-1").unwrap();
        cx.simulate_click(apply.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("output-error").is_some());
        cx.read(|cx| {
            let dialog = view.read(cx).controls.dialog.as_ref().unwrap();
            let Panel::Output(output) = &dialog.panel else {
                panic!("export")
            };
            assert_eq!(output.scope, Row::Range);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn export_names_the_printed_label_beside_the_pdf_page(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.document.as_mut().unwrap().labels = crate::page_labels::PageLabels::from_ranges(
                &[crate::history::metadata::LabelRange {
                    start_page: 1,
                    style: Some("r".into()),
                    prefix: String::new(),
                    start_number: 1,
                }],
                viewer.pages().len(),
            );
            viewer.open_output(Action::ExportImages, window, cx);
            let Some(Dialog {
                panel: Panel::Output(dialog),
                ..
            }) = &mut viewer.controls.dialog
            else {
                panic!("export dialog");
            };
            dialog.scope = Row::Current;
            let s = Strings::default();
            assert_eq!(
                dialog.caption(Row::Current, &s),
                "Current page (i · PDF page 1)"
            );
            assert!(dialog.export_summary(&s, cx).contains("(i · PDF page 1)"));
        });
    }

    #[gpui::test]
    fn the_page_menu_exports_its_own_page(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            assert_eq!(viewer.page, 1);
            assert!(viewer.rail.selection.is_empty());
            let targets = Targets {
                pages: vec![2],
                generation: viewer.shown_generation(),
            };
            let entries = viewer.page_menu_entries(targets, viewer.focus_state(window, cx), cx);
            let (label, target, pages) = entries
                .into_iter()
                .find_map(|entry| match entry {
                    ui::MenuEntry::Item(item) => match item.value {
                        super::super::Choice::Command {
                            action: Action::ExportImages,
                            target,
                            pages,
                            ..
                        } if !item.disabled => Some((item.label, target, pages)),
                        _ => None,
                    },
                    _ => None,
                })
                .expect("the page menu exports");
            assert_eq!(
                label.to_string(),
                Strings::default().text("pageOps.exportPages")
            );
            let source = crate::shell::commands::Origin::Menu;
            viewer.dispatch_on(Action::ExportImages, source, target, pages, window, cx);
            let Some(Dialog {
                panel: Panel::Output(dialog),
                ..
            }) = &viewer.controls.dialog
            else {
                panic!("export dialog");
            };
            assert_eq!(dialog.scope, Row::Selected);
            assert_eq!(dialog.selection, [3]);
        });
    }

    /// Job 2 (C3 ui::Dialog): Output, OCR, and Optimize dialogs all render via `ui::Dialog`
    /// and dismiss cleanly without leaving residual dialog state.
    #[gpui::test]
    fn output_ocr_and_optimize_dialogs_render_through_ui_dialog_and_dismiss(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::catalog::Command;
        use crate::shell::commands::Action;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("dialogs-dismiss", cx);
        let opens: [fn(&mut Viewer, &mut Window, &mut Context<Viewer>); 3] = [
            |viewer, window, cx| viewer.open_output(Action::Reader(Command::Print), window, cx),
            |viewer, window, cx| viewer.open_ocr(window, cx),
            |viewer, window, cx| viewer.optimize_open(window, cx),
        ];
        for open in opens {
            for (change, shown) in [(open, true), (Viewer::dismiss, false)] {
                cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| change(viewer, window, cx));
                    window.draw(cx).clear(cx);
                });
                assert_eq!(cx.debug_bounds("dialog-surface").is_some(), shown);
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn print_opened_by_keyboard_preserves_selection_and_keeps_close_reachable(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("print-keyboard-close", cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                if let Some(doc) = viewer.document.as_mut() {
                    let first = doc.pages[0];
                    doc.pages.resize(5, first);
                }
                viewer.rail.selection.toggle(2);
                viewer.rail.selection.toggle(4);
                viewer.open_output(Action::Reader(Command::Print), window, cx);
                let Some(Dialog {
                    panel: Panel::Output(dialog),
                    selected,
                    ..
                }) = &viewer.controls.dialog
                else {
                    panic!("print dialog should be open");
                };
                assert_eq!(dialog.scope, Row::Selected);
                assert_eq!(dialog.rows().get(*selected).copied(), Some(Row::Selected));
            });
        });
        cx.run_until_parked();

        // Space keeps the selected pages.
        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        cx.read(|cx| {
            let Some(Dialog {
                panel: Panel::Output(dialog),
                ..
            }) = &view.read(cx).controls.dialog
            else {
                panic!("Print should stay open on Selected scope");
            };
            assert_eq!(dialog.scope, Row::Selected);
            assert_eq!(dialog.selection, vec![2, 4]);
        });

        // Stepping back twice lands on All and Enter selects All.
        cx.simulate_keystrokes("shift-tab shift-tab enter");
        cx.run_until_parked();
        cx.read(|cx| {
            let Some(Dialog {
                panel: Panel::Output(dialog),
                ..
            }) = &view.read(cx).controls.dialog
            else {
                panic!("Print must stay open after selecting All");
            };
            assert_eq!(dialog.scope, Row::All);
        });

        // Shift+Tab from All reaches Close and Enter dismisses the dialog.
        cx.simulate_keystrokes("shift-tab enter");
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(
                view.read(cx).controls.dialog.is_none(),
                "Enter on Close must dismiss Print"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn print_dialog_does_not_start_on_its_close_button(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("print-no-close-ring", cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        // Simulate keyboard input so `window.last_input_was_keyboard()` is true
        // (matching opening Print via Ctrl+P / Cmd+P).
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::Reader(Command::Print), window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("dialog-close").is_some());
        cx.update(|_, cx| {
            let dialog = view
                .read(cx)
                .controls
                .dialog
                .as_ref()
                .expect("Print dialog must open");
            let Panel::Output(output) = &dialog.panel else {
                panic!("expected Print output dialog");
            };
            let rows = output.rows();
            assert_ne!(
                rows.get(dialog.selected).copied(),
                Some(Row::Close),
                "Print dialog must not start with focus on the Close (X) button"
            );
        });

        // Close remains keyboard-reachable via Shift+Tab and activates on Enter.
        cx.simulate_keystrokes("shift-tab");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|_, cx| {
            let dialog = view
                .read(cx)
                .controls
                .dialog
                .as_ref()
                .expect("Print dialog still open");
            let Panel::Output(output) = &dialog.panel else {
                panic!("expected Print output dialog");
            };
            assert_eq!(
                output.rows().get(dialog.selected).copied(),
                Some(Row::Close)
            );
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.read(|cx| assert!(view.read(cx).controls.dialog.is_none()));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// R08.4: Large-volume DjVu direct-raster options respect Stable's 8 billion
    /// effective-pixel cap (`djvuConversionPolicy.ts`).
    #[test]
    fn djvu_direct_raster_policy_blocks_oversized_subsamples_matching_stable() {
        let page = crate::layout::PageBox {
            view_box: [0.0, 0.0, 2000.0, 4000.0],
            rotation: 0,
            user_unit: 72.0 / 300.0,
        };
        // Never shift another page's resolution into the missing position.
        let invalid = crate::layout::PageBox {
            view_box: [0.; 4],
            ..page
        };
        assert!(page_metrics_from_boxes(&[invalid, page]).is_none());
        let metrics_1000 = page_metrics_from_boxes(&vec![page; 1000]).unwrap();
        let src_1000 = djvu_convert::estimate_source(1000, 300, Some(&metrics_1000), None);
        assert_eq!(src_1000.source_pixels, 8_000_000_000);
        assert_eq!(src_1000.recommended_subsample, 1);
        assert!(djvu_convert::preset_allowed(src_1000, Conversion::Original));
        assert!(djvu_convert::preset_allowed(src_1000, Conversion::Half));
        assert!(djvu_convert::preset_allowed(src_1000, Conversion::Quarter));

        let metrics_1001 = page_metrics_from_boxes(&vec![page; 1001]).unwrap();
        let src_1001 = djvu_convert::estimate_source(1001, 300, Some(&metrics_1001), None);
        assert_eq!(src_1001.source_pixels, 8_008_000_000);
        assert_eq!(src_1001.recommended_subsample, 2);
        assert!(!djvu_convert::preset_allowed(
            src_1001,
            Conversion::Original
        ));
        assert!(djvu_convert::preset_allowed(src_1001, Conversion::Half));
        assert!(djvu_convert::preset_allowed(src_1001, Conversion::Quarter));
        assert!(djvu_convert::preset_allowed(
            src_1001,
            Conversion::CompactArchival
        ));
    }

    #[gpui::test]
    fn export_stalled_djvu_reads_can_be_dismissed_before_the_drive_recovers(
        cx: &mut gpui::TestAppContext,
    ) {
        let _lock = TEST_DJVU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("stalled-djvu", cx);
        let mut guard =
            crate::jobs::files::testing::Guard::new(2, std::time::Duration::from_secs(3600));
        guard.hold(cx.read(|cx| view.read(cx).document.as_ref().unwrap().grant.path.clone()));
        cx.update(|window, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir).unwrap());
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::ConvertDjvu, window, cx)
            });
        });
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            let dialog = viewer.output_dialog_mut().unwrap();
            assert!(dialog.djvu_info.is_waiting());
            let key = dialog.djvu_info_gen;
            dialog.djvu_info.set_ready(
                key,
                Ok(DjvuConvertInfo {
                    page_count: 2,
                    source_dpi: 300,
                    has_bookmarks: false,
                    page_sizes: None,
                }),
            );
            viewer.set_advanced_open(true, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert!(
                    viewer
                        .output_dialog_mut()
                        .unwrap()
                        .djvu_estimates
                        .is_waiting()
                );
                viewer.dismiss(window, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(guard.waiting_count(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn djvu_convert_loads_metadata_retries_on_error_and_lazily_estimates_when_advanced_opens(
        cx: &mut gpui::TestAppContext,
    ) {
        let _djvu_guard = TEST_DJVU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Judges the finished surface, not its fade.
        cx.update(|cx| cx.set_reduce_motion(true));
        use gpui::{Modifiers, size};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let info_calls = Arc::new(AtomicUsize::new(0));
        let est_calls = Arc::new(AtomicUsize::new(0));
        {
            let info_calls = info_calls.clone();
            let est_calls = est_calls.clone();
            *TEST_DJVU_HOOKS.lock().unwrap() = Some(TestDjvuHooks {
                info_loader: Some(Box::new(move || {
                    let n = info_calls.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        Err(crate::engine::Error::new("djvu", "Simulated read error"))
                    } else {
                        Ok(DjvuConvertInfo {
                            page_count: 1001,
                            source_dpi: 300,
                            has_bookmarks: true,
                            page_sizes: Some(vec![
                                PageMetric {
                                    width: 2000,
                                    height: 4000,
                                    dpi: 300,
                                };
                                1001
                            ]),
                        })
                    }
                })),
                estimate_loader: Some(Box::new(move |info| {
                    est_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(vec![
                        SizeEstimate {
                            subsample: 1,
                            estimated_bytes: 50_000_000,
                            bytes_per_page: 50_000_000.0 / f64::from(info.page_count),
                        },
                        SizeEstimate {
                            subsample: 2,
                            estimated_bytes: 12_500_000,
                            bytes_per_page: 12_500_000.0 / f64::from(info.page_count),
                        },
                        SizeEstimate {
                            subsample: 4,
                            estimated_bytes: 3_125_000,
                            bytes_per_page: 3_125_000.0 / f64::from(info.page_count),
                        },
                    ])
                })),
            });
        }

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("djvu-convert-lazy", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::ConvertDjvu, window, cx)
            });
        });
        cx.run_until_parked();

        // First metadata load failed: error alert + Retry button visible, estimator never started.
        assert_eq!(info_calls.load(Ordering::SeqCst), 1);
        assert_eq!(est_calls.load(Ordering::SeqCst), 0);
        assert!(cx.debug_bounds("djvu-convert-info-error").is_some());
        cx.read(|cx| {
            let Some(Dialog {
                panel: Panel::Output(out),
                ..
            }) = &view.read(cx).controls.dialog
            else {
                panic!("DjVu dialog open")
            };
            assert_eq!(
                out.djvu_info_error(),
                Some(
                    cx.global::<Settings>()
                        .active
                        .strings
                        .text("errors.file.invalidDjvu")
                )
            );
        });
        let body_open = cx.debug_bounds("dialog-body").expect("dialog body");
        let meta_open = cx.debug_bounds("djvu-convert-meta").expect("djvu meta");
        assert!(
            meta_open.top() >= body_open.top(),
            "DjVu Convert must open scrolled to the top"
        );
        let retry = cx
            .debug_bounds("djvu-convert-info-retry")
            .expect("Retry button on DjVu metadata error");
        let bm_before = cx
            .debug_bounds("djvu-preserve-bookmarks")
            .expect("bookmarks row stays visible and disabled before metadata loads");
        let bm_cb_before = cx
            .debug_bounds("djvu-preserve-bookmarks-cb-box")
            .expect("bookmarks checkbox rendered while disabled");
        cx.simulate_click(bm_cb_before.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let Some(Dialog {
                panel: Panel::Output(out),
                ..
            }) = &view.read(cx).controls.dialog
            else {
                panic!("djvu dialog open");
            };
            assert!(
                out.bookmarks,
                "disabled bookmarks checkbox must ignore clicks"
            );
        });

        // Click Retry -> succeeds with 1001 pages, bookmarks available, still zero estimator calls.
        cx.simulate_click(retry.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(info_calls.load(Ordering::SeqCst), 2);
        assert_eq!(est_calls.load(Ordering::SeqCst), 0);
        assert!(cx.debug_bounds("djvu-convert-info-error").is_none());
        let bm_after = cx
            .debug_bounds("djvu-preserve-bookmarks")
            .expect("bookmarks row visible after metadata loads");
        assert_eq!(
            bm_before.size.height, bm_after.size.height,
            "bookmarks row height must not change when metadata resolves"
        );

        let adv_trigger = cx
            .debug_bounds("djvu-advanced-toggle-trigger")
            .expect("Disclosure trigger for Advanced raster");
        let full_quality = cx.debug_bounds("djvu-compact-presets-2").unwrap();
        let body = cx.debug_bounds("dialog-body").unwrap();
        assert!(body.contains(&full_quality.bottom_right()));
        assert!(body.contains(&adv_trigger.bottom_right()));
        assert!(
            cx.debug_bounds("scope-range").is_none(),
            "DjVu Convert hides the range field until Range is selected"
        );
        cx.simulate_resize(size(px(1100.), px(1500.)));
        cx.run_until_parked();
        let adv_trigger = cx.debug_bounds("djvu-advanced-toggle-trigger").unwrap();
        cx.simulate_click(adv_trigger.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(est_calls.load(Ordering::SeqCst), 1);
        assert!(cx.debug_bounds("djvu-direct-presets").is_some());

        // Clicking a compact RadioCard and an allowed direct RadioCard updates conversion;
        // clicking the blocked Full Quality card (1001 pages > 8B px) is ignored.
        let compact_small = cx
            .debug_bounds("djvu-compact-presets-0")
            .expect("Compact small RadioCard");
        cx.simulate_click(compact_small.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let Some(Dialog {
                panel: Panel::Output(out),
                ..
            }) = &view.read(cx).controls.dialog
            else {
                panic!("djvu dialog open");
            };
            assert_eq!(out.conversion, Conversion::CompactSmall);
        });

        let direct_full_blocked = cx
            .debug_bounds("djvu-direct-presets-0")
            .expect("Blocked direct Full Quality RadioCard");
        cx.simulate_click(direct_full_blocked.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let Some(Dialog {
                panel: Panel::Output(out),
                ..
            }) = &view.read(cx).controls.dialog
            else {
                panic!("djvu dialog open");
            };
            assert_eq!(
                out.conversion,
                Conversion::CompactSmall,
                "blocked direct preset must not be selectable"
            );
        });

        let direct_half = cx
            .debug_bounds("djvu-direct-presets-1")
            .expect("Allowed direct Half RadioCard");
        cx.simulate_click(direct_half.center(), Modifiers::none());
        cx.run_until_parked();

        // Clicking Track H's Checkbox toggles preserve_bookmarks.
        let bm_cb = cx
            .debug_bounds("djvu-preserve-bookmarks-cb-box")
            .expect("Bookmarks checkbox box");
        cx.simulate_click(bm_cb.center(), Modifiers::none());
        cx.run_until_parked();

        cx.read(|cx| {
            let Some(Dialog {
                panel: Panel::Output(out),
                ..
            }) = &view.read(cx).controls.dialog
            else {
                panic!("djvu dialog open");
            };
            assert_eq!(out.djvu_estimates_slice().len(), 3);
            assert_eq!(out.conversion, Conversion::Half);
            assert!(!out.bookmarks);
            assert!(!out.djvu_preset_allowed(Conversion::Original, cx));
            assert!(out.djvu_preset_allowed(Conversion::Half, cx));
            assert!(out.djvu_preset_allowed(Conversion::Quarter, cx));
            // Keep Next's page range in DjVu Convert:
            assert!(out.rows().contains(&Row::Range));
        });

        for id in [
            "output-row-1-indicator",
            "djvu-direct-presets-0",
            "output-row-0-indicator",
        ] {
            let point = cx.debug_bounds(id).unwrap().center();
            cx.simulate_click(point, Modifiers::none());
            cx.run_until_parked();
        }
        cx.read(|cx| {
            let Panel::Output(d) = &view.read(cx).controls.dialog.as_ref().unwrap().panel else {
                panic!()
            };
            assert_eq!(d.conversion, Conversion::Original);
            assert!(!d.djvu_preset_allowed(d.conversion, cx));
        });
        cx.simulate_keystrokes("shift-tab shift-tab shift-tab shift-tab");
        cx.run_until_parked();
        cx.read(|cx| {
            let dialog = view.read(cx).controls.dialog.as_ref().unwrap();
            let Panel::Output(d) = &dialog.panel else {
                panic!()
            };
            assert_eq!(d.rows()[dialog.selected], Row::Apply);
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            cx.read(|cx| view.read(cx).controls.dialog.is_some() && !view.read(cx).exporting()),
            "a grey Convert must not start"
        );

        // Header and footer remain inside viewport on normal (1120x820), low (960x460), and
        // narrow (480x640 at 125%) windows, and wheel scrolling inside dialog-body moves content.
        cx.simulate_resize(size(px(1120.), px(820.)));
        cx.run_until_parked();
        let norm_body = cx.debug_bounds("dialog-body").expect("normal body");
        let norm_meta_before = cx.debug_bounds("djvu-convert-meta").expect("normal meta");
        cx.simulate_event(gpui::ScrollEvent {
            position: norm_body.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-140.))),
            modifiers: Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        cx.run_until_parked();
        let norm_meta_after = cx
            .debug_bounds("djvu-convert-meta")
            .expect("normal meta after scroll");
        assert!(
            norm_meta_after.top() < norm_meta_before.top() - px(20.),
            "1120x820 dialog-body must scroll on wheel (before={:?}, after={:?})",
            norm_meta_before.top(),
            norm_meta_after.top()
        );

        cx.simulate_resize(size(px(960.), px(460.)));
        cx.run_until_parked();
        let low_header = cx.debug_bounds("dialog-header").expect("low header");
        let low_cancel = cx.debug_bounds("dialog-button-0").expect("low cancel");
        let low_apply = cx.debug_bounds("dialog-button-1").expect("low apply");
        assert!(low_header.top() >= px(32.), "low window header top margin");
        assert!(
            low_cancel.bottom() <= px(460. - 12.),
            "low window cancel must stay inside window with gutter"
        );
        assert!(
            low_apply.bottom() <= px(460. - 12.),
            "low window apply must stay inside window with gutter"
        );

        cx.update(|_, cx| {
            cx.set_global(Settings::load(Some(&dir)));
            Settings::set_preference(crate::shell::settings::PreferenceEdit::UiScale(4), cx);
        });
        assert!((cx.read(|cx| Look::of(cx).text_scale()) - 1.25).abs() < 1e-4);
        cx.simulate_resize(size(px(480.), px(640.)));
        for locale_idx in 0..9 {
            cx.update(|_, cx| {
                Settings::set_preference(
                    crate::shell::settings::PreferenceEdit::Locale(locale_idx),
                    cx,
                );
            });
            cx.run_until_parked();
            let footer_cancel = cx
                .debug_bounds("dialog-button-0")
                .expect("footer cancel visible on narrow 125%");
            let footer_apply = cx
                .debug_bounds("dialog-button-1")
                .expect("footer convert visible on narrow 125%");
            assert!(
                footer_cancel.bottom() <= px(640. - 12.),
                "locale {locale_idx}: footer cancel clipped near 640px"
            );
            assert!(
                footer_apply.bottom() <= px(640. - 12.),
                "locale {locale_idx}: footer convert clipped near 640px"
            );
        }

        *TEST_DJVU_HOOKS.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn export_images_format_select_updates_target_and_stays_in_sync_with_keyboard(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::size;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("export-format-select", cx);
        cx.simulate_resize(size(px(1024.), px(684.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::ExportImages, window, cx)
            });
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("output-format-row").is_some(),
            "Export Images must render the ui::Select format row"
        );
        let format_select = |cx: &gpui::App| {
            let Some(Dialog {
                panel: Panel::Output(out),
                ..
            }) = &view.read(cx).controls.dialog
            else {
                panic!("export dialog open");
            };
            out.selects
                .iter()
                .find(|s| s.row == Row::Format)
                .expect("format select")
                .field
                .clone()
        };
        // Tab onto the Format row; Enter opens the dropdown instead of silently cycling it,
        // and while open the dropdown owns Down/Enter rather than the dialog stealing them.
        for _ in 0..8 {
            let on_format = cx.read(|cx| {
                let Some(Dialog {
                    panel: Panel::Output(out),
                    selected,
                    ..
                }) = &view.read(cx).controls.dialog
                else {
                    return false;
                };
                out.rows().get(*selected) == Some(&Row::Format)
            });
            if on_format {
                break;
            }
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
        }
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            cx.read(|cx| format_select(cx).read(cx).is_open()),
            "Enter on Format row must open the Select dropdown"
        );
        assert!(
            cx.read(|cx| matches!(
                view.read(cx).controls.dialog,
                Some(Dialog {
                    panel: Panel::Output(ref out),
                    ..
                }) if matches!(out.target, Target::File(Format::Png))
            )),
            "opening Format must not cycle the value"
        );
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.read(|cx| {
            let sel = format_select(cx);
            assert!(!sel.read(cx).is_open(), "Enter picks the option and closes");
            assert!(
                matches!(sel.read(cx).selected(), Some(Setting::Format(Format::Jpeg))),
                "Select must reflect JPEG"
            );
            let Some(Dialog {
                panel: Panel::Output(out),
                ..
            }) = &view.read(cx).controls.dialog
            else {
                panic!("export dialog open");
            };
            assert!(matches!(out.target, Target::File(Format::Jpeg)));
        });
        // Space also opens the dropdown, and Escape closes only the dropdown.
        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        assert!(cx.read(|cx| format_select(cx).read(cx).is_open()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!cx.read(|cx| format_select(cx).read(cx).is_open()));
        assert!(cx.read(|cx| view.read(cx).controls.dialog.is_some()));
        // Right arrow cycles both Target and Select in lockstep.
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        cx.read(|cx| {
            let Some(Dialog {
                panel: Panel::Output(out),
                ..
            }) = &view.read(cx).controls.dialog
            else {
                panic!("export dialog open");
            };
            assert!(matches!(out.target, Target::File(Format::Tiff)));
            assert!(
                matches!(
                    format_select(cx).read(cx).selected(),
                    Some(Setting::Format(Format::Tiff))
                ),
                "Select must reflect TIFF"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn djvu_convert_dialog_controls_stay_stable_across_every_frame_on_estimate_load(
        cx: &mut gpui::TestAppContext,
    ) {
        let _djvu_guard = TEST_DJVU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("djvu-every-frame", cx);
        *TEST_DJVU_HOOKS.lock().unwrap() = Some(TestDjvuHooks {
            info_loader: Some(Box::new(|| {
                Ok(DjvuConvertInfo {
                    page_count: 10,
                    source_dpi: 300,
                    has_bookmarks: true,
                    page_sizes: None,
                })
            })),
            estimate_loader: Some(Box::new(|_| {
                Ok(vec![
                    SizeEstimate {
                        subsample: 1,
                        estimated_bytes: 20_000_000,
                        bytes_per_page: 2_000_000.0,
                    },
                    SizeEstimate {
                        subsample: 2,
                        estimated_bytes: 5_000_000,
                        bytes_per_page: 500_000.0,
                    },
                    SizeEstimate {
                        subsample: 4,
                        estimated_bytes: 1_500_000,
                        bytes_per_page: 150_000.0,
                    },
                ])
            })),
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::ConvertDjvu, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let selectors = ["djvu-convert-meta", "djvu-preserve-bookmarks"];
        let frames = crate::ui::kept::assert_stable_across_frames(cx, &selectors, |cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_advanced_open(true, cx);
            });
        });
        assert!(
            frames[0].iter().all(|&seen| seen) && frames.last().unwrap().iter().all(|&seen| seen),
            "expected DjVu Convert metadata and bookmark controls present across every frame: {frames:?}"
        );
        *TEST_DJVU_HOOKS.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn output_dialog_tab_order_accessibility_and_djvu_initial_focus(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("output-a11y-order-djvu", cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();

        // Open Print WITHOUT prior keyboard input (`last_input_was_keyboard() == false`).
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::Reader(Command::Print), window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let dialog = view
                .read(cx)
                .controls
                .dialog
                .as_ref()
                .expect("Print dialog open");
            let Panel::Output(output) = &dialog.panel else {
                panic!("expected Print output dialog");
            };
            let rows = output.rows();
            assert_eq!(
                rows.first().copied(),
                Some(Row::Close),
                "DOM/Tab order must start with Row::Close: {rows:?}"
            );
            assert_eq!(
                &rows[rows.len() - 2..],
                &[Row::Cancel, Row::Apply],
                "Footer Tab order must match DOM order [Cancel, Apply]: {rows:?}"
            );
            assert_eq!(
                rows.get(dialog.selected).copied(),
                Some(Row::All),
                "Print dialog must start on active scope Row::All"
            );
            // Semantic aria_active_descendant must still be reported on non-keyboard open.
            let tree: serde_json::Value =
                serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            let active_id = tree["active_descendant_focus"]
                .as_str()
                .expect("non-keyboard open must still report active_descendant_focus");
            let active_node = &tree["nodes"][active_id];
            assert_eq!(
                active_node["aria"]["role"], "RadioButton",
                "initial active descendant should be the All pages radio: {active_node}"
            );
        });

        // Shift+Tab from All lands on Close and exposes aria_active_descendant on dialog-close.
        cx.simulate_keystrokes("shift-tab");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree: serde_json::Value =
                serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            let active_id = tree["active_descendant_focus"]
                .as_str()
                .expect("dialog-close must report active_descendant_focus when active");
            let active_node = &tree["nodes"][active_id];
            assert_eq!(active_node["aria"]["role"], "Button");
            assert_eq!(active_node["aria"]["label"], "Close");
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        // DjVu Convert must start on Row::All (not invisible Row::Conversion) and Enter starts
        // the conversion like the main Convert button.
        let _djvu_guard = TEST_DJVU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *TEST_DJVU_HOOKS.lock().unwrap() = Some(TestDjvuHooks {
            info_loader: Some(Box::new(|| {
                Ok(DjvuConvertInfo {
                    page_count: 10,
                    source_dpi: 300,
                    has_bookmarks: true,
                    page_sizes: None,
                })
            })),
            estimate_loader: None,
        });
        cx.update(|window, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir.join("profile")).unwrap());
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::ConvertDjvu, window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let dialog = view
                .read(cx)
                .controls
                .dialog
                .as_ref()
                .expect("DjVu Convert dialog open");
            let Panel::Output(output) = &dialog.panel else {
                panic!("expected DjVu Convert dialog");
            };
            assert!(output.djvu_info_ok().is_some());
            assert_eq!(
                output.rows().get(dialog.selected).copied(),
                Some(Row::All),
                "DjVu Convert must start on Row::All, not invisible Row::Conversion"
            );
            assert_eq!(output.conversion, Conversion::CompactBalanced);
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path());
        cx.read(|cx| assert!(view.read(cx).controls.dialog.is_none()));
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        *TEST_DJVU_HOOKS.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn command_targets_table_covers_every_command_entry_point_and_selection(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::Choice;
        use crate::shell::catalog::Command as Cmd;
        use crate::shell::commands::Origin;
        use Action::*;

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("command-targets", cx);
        cx.simulate_resize(gpui::size(px(760.), px(900.)));
        cx.refresh().unwrap();
        cx.run_until_parked();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert_eq!(viewer.pages().len(), 4);
                viewer.page = 2; // 0-based page 1

                #[derive(Clone, Copy, Debug)]
                enum Way {
                    Menu,
                    Platform,
                    Toolbar,
                    Keyboard,
                    Agent,
                    PageMenu4,
                }
                let ways = [
                    Way::Menu,
                    Way::Platform,
                    Way::Toolbar,
                    Way::Keyboard,
                    Way::Agent,
                    Way::PageMenu4,
                ];
                let selections: &[(&str, &[usize], &[u32])] = &[
                    ("none", &[], &[]),
                    ("some", &[1, 3], &[0, 2]),
                    ("all", &[1, 2, 3, 4], &[0, 1, 2, 3]),
                ];
                let commands = [
                    Reader(Cmd::Print),
                    ExportPdf,
                    SplitPages,
                    CombinePages,
                    ExportImages,
                    ExportTiff,
                    Reader(Cmd::ExportDocx),
                    ConvertDjvu,
                    Reader(Cmd::Crop),
                    RotatePagesClockwise,
                    RotatePagesCounterclockwise,
                    ExtractPages,
                    EqualizePageSizes,
                    InsertBlankPage,
                    InsertPagesBefore,
                    InsertPagesAfter,
                    MovePagesUp,
                    MovePagesDown,
                    DeletePages,
                    Reader(Cmd::PrintCurrentPage),
                    SetOpeningPage,
                ];

                for &(sel_name, sel_one_based, sel_zero) in selections {
                    viewer.rail.selection.set(sel_one_based.iter().copied());
                    let sel_or_cur: &[u32] = if sel_zero.is_empty() { &[1] } else { sel_zero };
                    let page_menu_4: &[u32] = if sel_one_based.contains(&4) {
                        sel_zero
                    } else {
                        &[3]
                    };

                    for &action in &commands {
                        for &way in &ways {
                            let (source, captured) = match way {
                                Way::Menu => (Origin::Menu, None),
                                Way::Platform => (Origin::Platform, None),
                                Way::Toolbar => (Origin::Toolbar, None),
                                Way::Keyboard => (Origin::Keyboard, None),
                                Way::Agent => (Origin::Agent, None),
                                Way::PageMenu4 => (Origin::Menu, Some(viewer.page_targets_at(4))),
                            };
                            let expected: &[u32] = match way {
                                Way::PageMenu4 => page_menu_4,
                                _ => match action {
                                    Reader(Cmd::Print | Cmd::ExportDocx | Cmd::Crop)
                                    | ExportPdf
                                    | SplitPages
                                    | CombinePages
                                    | ExportImages
                                    | ExportTiff
                                    | ConvertDjvu
                                    | DeletePages => sel_zero,
                                    Reader(Cmd::PrintCurrentPage) | SetOpeningPage => &[1],
                                    InsertPagesAfter if matches!(way, Way::Platform) => &[3],
                                    RotatePagesClockwise
                                    | RotatePagesCounterclockwise
                                    | ExtractPages
                                        if matches!(way, Way::Agent) =>
                                    {
                                        sel_zero
                                    }
                                    RotatePagesClockwise
                                    | RotatePagesCounterclockwise
                                    | ExtractPages
                                    | EqualizePageSizes
                                    | InsertBlankPage
                                    | InsertPagesBefore
                                    | InsertPagesAfter
                                    | MovePagesUp
                                    | MovePagesDown => sel_or_cur,
                                    _ => unreachable!(),
                                },
                            };
                            let got = viewer.command_targets(action, source, captured);
                            assert_eq!(
                                got.pages.as_slice(),
                                expected,
                                "action={action:?} way={way:?} selection={sel_name}"
                            );
                        }
                    }
                }

                // End-to-end check at 760 px (where Print folds into More Tools): with nothing
                // selected on page 2, opening Print, Export PDF, Export Images, and Export TIFF
                // from More Tools must open on All pages, with no pre-filled pages on the choice.
                viewer.rail.selection.clear();
                viewer.page = 2;
                let target = viewer.document.as_ref().map(|d| d.id);
                for action in [Reader(Cmd::Print), ExportPdf, ExportImages, ExportTiff] {
                    viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
                    let choice = viewer
                        .controls
                        .menu_choice(action, cx)
                        .unwrap_or_else(|| panic!("{action:?} present in More Tools"));
                    assert!(
                        matches!(choice, Choice::Command { pages: None, .. }),
                        "More Tools must not pre-fill pages for {action:?}"
                    );
                    viewer.chosen(choice, window, cx);
                    let Some(Dialog {
                        panel: Panel::Output(dialog),
                        ..
                    }) = &viewer.controls.dialog
                    else {
                        panic!("{action:?} must open Output dialog");
                    };
                    assert_eq!(
                        dialog.scope,
                        Row::All,
                        "{action:?} from More Tools must open on All pages with nothing selected"
                    );
                    assert!(dialog.selection.is_empty());
                    viewer.dismiss(window, cx);
                }

                // App Menu Insert Pages uses Origin::Platform (appends at end: page 4), while
                // More Tools Insert Pages After uses Origin::Menu (current page: page 2).
                viewer.app_menu_from(gpui::Bounds::default(), window, cx);
                let Choice::Command {
                    origin: app_origin,
                    pages: app_pages,
                    ..
                } = viewer
                    .controls
                    .menu_choice(Action::InsertPagesAfter, cx)
                    .expect("InsertPagesAfter in App Menu")
                else {
                    unreachable!();
                };
                viewer.close_menu(window, cx);
                assert_eq!(
                    viewer
                        .command_targets(Action::InsertPagesAfter, app_origin, app_pages)
                        .pages,
                    [3],
                    "App Menu Insert Pages appends at end (0.2.2)"
                );

                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
                let Choice::Command {
                    origin: more_origin,
                    pages: more_pages,
                    ..
                } = viewer
                    .controls
                    .menu_choice(Action::InsertPagesAfter, cx)
                    .expect("InsertPagesAfter in More Tools")
                else {
                    unreachable!();
                };
                viewer.close_menu(window, cx);
                assert_eq!(
                    viewer
                        .command_targets(Action::InsertPagesAfter, more_origin, more_pages)
                        .pages,
                    [1],
                    "More Tools Insert Pages After uses current page"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn output_dialog_keeps_selected_scope_disabled_without_selection(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("print-selected-grey", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_output(Action::Reader(Command::Print), window, cx)
            });
            window.draw(cx).clear(cx);
        });
        let selected = cx
            .debug_bounds("output-row-2")
            .expect("Selected radio must stay in place when no pages are selected");
        assert!(
            cx.debug_bounds("output-row-3").is_some(),
            "Range radio stays after Selected"
        );
        cx.simulate_click(selected.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let Some(crate::viewport::controls::Panel::Output(dialog)) =
                view.read(cx).controls.dialog.as_ref().map(|d| &d.panel)
            else {
                panic!("output dialog open");
            };
            assert_eq!(
                dialog.scope,
                Row::All,
                "clicking disabled Selected radio must not select it"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn djvu_info_error_reports_damaged_or_unreadable_file() {
        let strings = Strings::new(crate::shell::catalog::language("en"));
        let book = std::path::Path::new("/books/scan.djvu");

        for code in ["invalid-djvu", "djvu", "native-failure", "invalid-request"] {
            let err = crate::engine::Error::new(code, "truncated chunk");
            assert_eq!(
                djvu_info_error_message(&err, Some(book), &strings),
                strings.text("errors.file.invalidDjvu"),
                "code={code}"
            );
        }
        assert_eq!(
            djvu_info_error_message(
                &crate::engine::Error::new("component", "missing p0001.djvu"),
                Some(book),
                &strings,
            ),
            strings.text("errors.file.djvuComponentsRequired")
        );
        let missing = djvu_info_error_message(
            &crate::engine::Error::new("not-found", "missing"),
            Some(book),
            &strings,
        );
        assert!(missing.contains("scan.djvu"), "{missing}");
        assert!(!missing.contains("{name}"), "{missing}");
        assert_eq!(
            djvu_info_error_message(
                &crate::engine::Error::new("open", "unavailable"),
                None,
                &strings,
            ),
            strings.text("errors.file.open")
        );
    }
}
