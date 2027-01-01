//! Every language, label key, icon name and reader command comes from the
//! shared TypeScript registry. Only inflate the current language.
use flate2::read::GzDecoder;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
};

#[derive(Clone, Copy)]
struct NumberFormat {
    decimal: &'static str,
    group: &'static str,
    min_group_digits: usize,
    percent_suffix: &'static str,
}

include!(concat!(env!("OUT_DIR"), "/catalog.rs"));

pub fn language(code: &str) -> usize {
    let code = code.trim().replace('_', "-");
    let find = |tag: &str| {
        LANGUAGES
            .iter()
            .position(|(id, _)| id.eq_ignore_ascii_case(tag))
    };
    find(&code)
        .or_else(|| code.split_once('-').and_then(|(base, _)| find(base)))
        .or_else(|| find(DEFAULT))
        .unwrap_or_default()
}

#[derive(Clone)]
pub struct Strings {
    pub language: usize,
    entries: Arc<HashMap<String, Value>>,
}

/// Only a known write location identifies the full volume. Combine may carry a file name
/// instead of diagnostics, so never interpret that name as an OS error.
/// The catalogue key for an annotation's kind (shared by the comments list and context menu).
pub(crate) fn annotation_kind_key(entity: &crate::history::annotations::Entity) -> &'static str {
    use crate::history::annotations::Kind;
    let field = |key: &str| entity.fields.get(key).and_then(serde_json::Value::as_str);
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

pub(crate) fn file_code(error: &crate::engine::Error) -> &str {
    use crate::engine::UserReason;
    match (&error.user_reason, error.code.as_str()) {
        (Some(UserReason::AppDiskFull(_)), _) => "app-disk-full",
        (Some(UserReason::TemporaryDiskFull(_)), _) => "temporary-disk-full",
        (_, code) if code == "input" || file_key(code).is_some() => code,
        (_, code) => crate::application::online::os_error_code(&error.message)
            .map(|number| {
                crate::pilot_edit::write_error_code(&std::io::Error::from_raw_os_error(number))
            })
            .filter(|cause| file_key(cause).is_some())
            .unwrap_or(code),
    }
}

pub(crate) fn file_error_key(error: &crate::engine::Error) -> Option<&'static str> {
    file_key(file_code(error))
}

pub(crate) fn file_key(code: &str) -> Option<&'static str> {
    Some(match code {
        "app-disk-full" => "errors.disk.appFull",
        "temporary-disk-full" => "errors.disk.temporaryFull",
        "disk-full" => "errors.disk.full",
        "online-only" => "errors.file.onlineOnly",
        "online-only-part" => "errors.file.partDownloadFailed",
        "file-changed" | "revision" | "stale-revision" => "errors.file.changed",
        "file-busy" => "errors.file.busy",
        "permission-denied" => "errors.file.accessDenied",
        _ => return None,
    })
}

/// Only catalogue text with typed values is a user-facing notice. Error details are not one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NoticeText {
    Key(&'static str),
    Limit(&'static str, usize),
    CopyPages(&'static str, crate::selection::copy::ProblemPages, usize),
    FileName(&'static str, String),
    /// A page operation that failed, with the word that the document is as it was.
    Unchanged(&'static str),
    /// A Save that failed, with the word that the reader's edits are still open.
    EditsOpen(&'static str),
    Picture {
        key: &'static str,
        page: usize,
        width: usize,
        height: usize,
    },
    Page(&'static str, usize),
    Path(&'static str, std::path::PathBuf),
}
impl NoticeText {
    pub(crate) fn key(&self) -> &'static str {
        match self {
            Self::Key(key)
            | Self::Limit(key, _)
            | Self::CopyPages(key, _, _)
            | Self::Page(key, _)
            | Self::Path(key, _)
            | Self::FileName(key, _)
            | Self::Unchanged(key)
            | Self::EditsOpen(key)
            | Self::Picture { key, .. } => key,
        }
    }
    pub(crate) fn render(&self, strings: &Strings) -> String {
        match self {
            Self::Key(key) => strings.text(key).to_owned(),
            Self::Limit(key, n) => strings
                .text(key)
                .replace("{limit}", &strings.format_uint(*n as u64)),
            Self::Page(key, n) => strings
                .text(key)
                .replace("{page}", &strings.format_uint(*n as u64)),
            Self::Path(key, path) => strings
                .text(key)
                .replace("{path}", &format!("\u{2068}{}\u{2069}", path.display())),
            Self::CopyPages(key, pages, total) => {
                let mut shown = 0;
                let mut runs = Vec::new();
                for &(start, end) in &pages.runs {
                    shown += end - start + 1;
                    let mut label = strings.format_uint(start as u64);
                    if start != end {
                        label.push('–');
                        label.push_str(&strings.format_uint(end as u64));
                    }
                    runs.push(label);
                }
                if shown < pages.count {
                    runs.push("…".into());
                }
                strings
                    .count(key, pages.count)
                    .replace("{total}", &strings.format_uint(*total as u64))
                    .replace("{pages}", &runs.join(", "))
            }
            Self::FileName(key, name) => strings
                .text(key)
                .replace("{fileName}", &format!("\u{2068}{name}\u{2069}")),
            Self::Unchanged(key) => format!(
                "{}. {}",
                strings.text(key).trim_end_matches('.'),
                strings.text("errors.pageOps.unchanged")
            ),
            Self::EditsOpen(key) => {
                format!(
                    "{} {}",
                    strings.text(key),
                    strings.text("errors.save.editsOpen")
                )
            }
            Self::Picture {
                key,
                page,
                width,
                height,
            } => [("{page}", page), ("{width}", width), ("{height}", height)]
                .into_iter()
                .fold(strings.text(key).to_owned(), |text, (slot, n)| {
                    text.replace(slot, &strings.format_uint(*n as u64))
                }),
        }
    }
    pub(crate) fn from_error(error: &crate::engine::Error, fallback: &'static str) -> Self {
        error
            .user_reason
            .as_ref()
            .map(Self::for_reason)
            .unwrap_or(Self::Key(fallback))
    }
    /// This refusal of a Save, for a document with or without `unsaved` edits: a Save As or a Repair also
    /// runs without any, and then no edits are still open. Stable's messages name them in one text.
    pub(crate) fn for_save(self, unsaved: bool) -> Self {
        let Self::Key(key) = self else {
            return self;
        };
        if unsaved {
            return match key {
                "errors.file.onlineOnly"
                | "errors.save.publicationUncertain"
                | "errors.save.publicationNotWritten"
                | "errors.save.signedOriginal"
                | "errors.save.incompleteOriginal"
                | "errors.save.nameTaken"
                | "errors.export.nameTaken"
                | "errors.save.reservedTarget"
                | "errors.save.reopenFailed"
                | "errors.save.otherFailure" => Self::EditsOpen(key),
                _ => self,
            };
        }
        Self::Key(match key {
            "errors.save.nativeFailure" => "errors.save.notCompleted",
            "errors.save.tooLargeForEdit" => "errors.save.tooLarge",
            "errors.save.originalChanged" => "errors.save.fileChanged",
            "errors.save.workingCopyMissing" => "errors.save.workingCopyGone",
            key => key,
        })
    }
    fn for_reason(reason: &crate::engine::UserReason) -> Self {
        use crate::engine::UserReason;
        match reason {
            UserReason::AnnotationGone => Self::Key("errors.annotation.gone"),
            UserReason::ReadOnlyLabel => Self::Key("errors.annotation.readOnlyLabel"),
            UserReason::IncompleteThread => Self::Key("annotations.incompleteThread"),
            UserReason::LockedNote => Self::Key("errors.annotation.lockedNote"),
            UserReason::LockedReply => Self::Key("errors.annotation.lockedReply"),
            UserReason::FreeTextEmpty => Self::Key("errors.annotation.enterText"),
            UserReason::TextBoxMoved => Self::Key("errors.annotation.textBoxMoved"),
            UserReason::FreeTextDraftKept => Self::Key("errors.annotation.draftKept"),
            UserReason::InkTooShort => Self::Key("errors.annotation.inkTooShort"),
            UserReason::InkTooComplex => Self::Key("errors.annotation.inkTooComplex"),
            UserReason::MarkupFragments(limit) => {
                Self::Limit("errors.annotation.markupFragments", *limit)
            }
            UserReason::ImageFormat => Self::Key("errors.annotation.imageFormat"),
            UserReason::ImageTooLarge => Self::Key("errors.annotation.imageTooLarge"),
            UserReason::ImageHtml => Self::Key("errors.annotation.imageHtml"),
            UserReason::ImageBytesMissing => Self::Key("errors.annotation.imageBytesMissing"),
            UserReason::ImageDamaged => Self::Key("errors.annotation.imageDamaged"),
            UserReason::PictureUnwritable {
                page,
                width,
                height,
            } => Self::Picture {
                key: "errors.annotation.pictureUnwritable",
                page: *page,
                width: *width,
                height: *height,
            },
            UserReason::FinishNote => Self::Key("errors.annotation.finishNote"),
            UserReason::FinishPicture => Self::Key("errors.annotation.finishPicture"),
            UserReason::FinishPageOperation => Self::Key("errors.annotation.finishPageOperation"),
            UserReason::PictureKept => Self::Key("errors.annotation.pictureKept"),
            UserReason::PictureLost(page) => Self::Page("errors.annotation.pictureLost", *page),
            UserReason::DocumentNotEditable => Self::Key("errors.annotation.documentNotEditable"),
            UserReason::HistoryBusy => Self::Key("errors.annotation.historyBusy"),
            UserReason::HistoryAfterSave => Self::Key("errors.annotation.historyAfterSave"),
            UserReason::HistoryFileChanged => Self::Key("errors.annotation.historyFileChanged"),
            UserReason::SignedOriginal => Self::Key("errors.save.signedOriginal"),
            UserReason::SaveReadingAnnotations => Self::Key("errors.save.readingAnnotations"),
            UserReason::AnnotationsUnreadable => {
                Self::Key("annotations.inventoryIncompleteDocumentParseFailure")
            }
            UserReason::BookmarkDepth(limit) => {
                Self::Limit("errors.annotation.bookmarkDepth", *limit)
            }
            UserReason::RecoveryNoteTooLong => Self::Key("errors.workspace.recoveryNoteTooLong"),
            UserReason::OutputNameTaken => Self::Key("errors.export.nameTaken"),
            UserReason::PublicationUncertain => Self::Key("errors.save.publicationUncertain"),
            UserReason::AppDiskFull(folder) => {
                Self::Path("errors.save.appDiskFull", folder.clone())
            }
            UserReason::TemporaryDiskFull(folder) => {
                Self::Path("errors.save.temporaryDiskFull", folder.clone())
            }
            UserReason::SaveUnknown(folder) => {
                Self::Path("errors.save.otherUnknown", folder.clone())
            }
            UserReason::ChangeUncertain => Self::Key("errors.pageOps.uncertain"),
            UserReason::CapturePixels(limit) => Self::Limit("errors.capture.smallerPixels", *limit),
            UserReason::CaptureMiB(limit) => Self::Limit("errors.capture.smallerFile", *limit),
        }
    }
}

impl Default for Strings {
    fn default() -> Self {
        Self::new(language(DEFAULT))
    }
}

impl Strings {
    pub fn new(language: usize) -> Self {
        // Reading a catalog is slow in a debug build, and tests ask for one in every frame.
        static READ: [OnceLock<Strings>; LANGUAGES.len()] =
            [const { OnceLock::new() }; LANGUAGES.len()];
        READ[language]
            .get_or_init(|| Self::for_product(language, crate::version::product_name()))
            .clone()
    }

    /// A text calls the app that shows it `{app}`. "EVB Viewer Next" is always the separate Next app.
    fn for_product(language: usize, product: &str) -> Self {
        let reader = GzDecoder::new(CATALOGS[language]);
        let mut entries: HashMap<String, Value> =
            serde_json::from_reader(reader).expect("embedded desktop translations");
        for entry in entries.values_mut() {
            if let Value::String(text) = entry
                && text.contains("{app}")
            {
                *text = text.replace("{app}", product);
            }
        }
        Self {
            language,
            entries: Arc::new(entries),
        }
    }

    pub fn text(&self, key: &'static str) -> &str {
        self.entries.get(key).and_then(Value::as_str).unwrap_or(key)
    }

    pub fn count(&self, key: &'static str, count: usize) -> String {
        let Some(leaf) = self.entries.get(key) else {
            return key.to_owned();
        };
        let forms = &leaf["forms"];
        let locale = LANGUAGES[self.language].0;
        // Integer cardinal rules for the languages in the registry. An explicit
        // zero takes precedence, just as in i18n-core/messageFormat.
        let form = match (locale, count) {
            (_, 0) if forms["zero"].is_string() => "zero",
            ("ru", n) if n % 10 == 1 && n % 100 != 11 => "one",
            ("ru", n) if (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)) => "few",
            ("ru", _) => "many",
            // Portuguese uses the plural form for zero ("0 páginas", "0 arquivos"),
            // matching i18n-core/messageFormat; only French treats 0 as singular.
            ("fr", 0) | (_, 1) => "one",
            ("fr" | "es" | "it" | "pt" | "pt-BR", n) if n > 0 && n.is_multiple_of(1_000_000) => {
                "many"
            }
            _ => "other",
        };
        forms[form]
            .as_str()
            .or_else(|| forms["other"].as_str())
            .or_else(|| leaf.as_str())
            .unwrap_or(key)
            .replace("{count}", &self.format_uint(count as u64))
    }

    fn number_format(&self) -> NumberFormat {
        NUMBER_FORMATS
            .get(self.language)
            .copied()
            .unwrap_or(NumberFormat {
                decimal: ".",
                group: ",",
                min_group_digits: 4,
                percent_suffix: "%",
            })
    }

    /// The locale's decimal separator (`.` in English, `,` in German/Russian/etc.).
    pub fn decimal_separator(&self) -> &'static str {
        self.number_format().decimal
    }

    /// What to do when the latest edits of `file` have no recovery copy.
    pub(crate) fn unprotected_edits(&self, error: &crate::engine::Error, file: String) -> String {
        let hint = NoticeText::FileName("errors.workspace.recoveryProtectionHint", file);
        let Some(reason) = &error.user_reason else {
            return hint.render(self);
        };
        let why = NoticeText::for_reason(reason).render(self);
        match reason {
            // A Save needs room on the same disk, so it cannot protect the edits either.
            crate::engine::UserReason::AppDiskFull(_) => why,
            _ => format!("{} {why}", hint.render(self)),
        }
    }

    /// Formats an unsigned integer with locale-appropriate thousands grouping,
    /// matching `Intl.NumberFormat(locale).format(value)`.
    /// The one wording of a size refusal, for a file that would not open and a page that would not
    /// draw. The engine names the picture as `WxH` and the limit as `exceeds the N px`; a refusal
    /// without both says `otherwise`.
    pub fn size_refusal(&self, message: &str, otherwise: &'static str) -> String {
        let parsed = || {
            let (subject, limit) = message.rsplit_once("exceeds the ")?;
            let (limit, _) = limit.split_once(" px")?;
            let limit: u64 = limit.parse().ok()?;
            let (width, height) = subject.split_whitespace().rev().find_map(|word| {
                let (width, height) = word.split_once('x')?;
                Some((width.parse::<u32>().ok()?, height.parse::<u32>().ok()?))
            })?;
            Some((width, height, limit))
        };
        let Some((width, height, limit)) = parsed() else {
            return self.text(otherwise).to_owned();
        };
        let megapixels = |pixels: u64| pixels as f64 / 1e6;
        self.text("errors.file.imageOverLimit")
            .replace("{width}", &width.to_string())
            .replace("{height}", &height.to_string())
            .replace(
                "{size}",
                &self.format_decimal(megapixels(u64::from(width) * u64::from(height)), 1),
            )
            .replace("{limit}", &self.format_decimal(megapixels(limit), 0))
    }

    pub fn format_uint(&self, value: u64) -> String {
        format_grouped_digits(&value.to_string(), self.number_format())
    }

    /// Formats a signed integer with locale-appropriate thousands grouping,
    /// matching `Intl.NumberFormat(locale).format(value)`.
    pub fn format_int(&self, value: i64) -> String {
        let digits = format_grouped_digits(&value.unsigned_abs().to_string(), self.number_format());
        if value < 0 {
            format!("-{digits}")
        } else {
            digits
        }
    }

    /// Formats a finite floating-point number with up to `max_fraction_digits`
    /// fractional digits, trimming trailing fractional zeros and normalizing `-0` to `0`,
    /// matching `Intl.NumberFormat(locale, { maximumFractionDigits })`.
    pub fn format_decimal(&self, value: f64, max_fraction_digits: usize) -> String {
        format_float(value, max_fraction_digits, true, self.number_format())
    }

    /// Formats a finite floating-point number with exactly `fraction_digits`
    /// fractional digits and normalizing `-0` to `0`, matching
    /// `Intl.NumberFormat(locale, { minimumFractionDigits, maximumFractionDigits })`.
    pub fn format_fixed(&self, value: f64, fraction_digits: usize) -> String {
        format_float(value, fraction_digits, false, self.number_format())
    }

    /// Formats an integer percentage value (e.g. `50` -> `"50%"` in English,
    /// `"50\u{a0}%"` in German/Russian/French/Spanish), matching
    /// `Intl.NumberFormat(locale, { style: 'percent' }).format(percent / 100)`.
    pub fn format_percent(&self, percent: i64) -> String {
        let fmt = self.number_format();
        format!("{}{}", self.format_int(percent), fmt.percent_suffix)
    }

    /// Formats a percentage value with exactly `fraction_digits` fractional digits, for a live
    /// value whose width should not change.
    pub fn format_percent_fixed(&self, percent: f64, fraction_digits: usize) -> String {
        let suffix = self.number_format().percent_suffix;
        format!("{}{suffix}", self.format_fixed(percent, fraction_digits))
    }

    /// Formats a byte count using Stable's `formatBytes` rules
    /// (`app/utils/formatters.ts`): localized units (`common.unit*`), localized
    /// decimal separator, and `Intl.NumberFormat`-matching thousands grouping.
    pub fn format_bytes(&self, bytes: u64) -> String {
        self.format_bytes_with_base(bytes, 1024)
    }

    /// The log export limit is expressed in decimal MB.
    pub fn format_log_bytes(&self, bytes: u64) -> String {
        self.format_bytes_with_base(bytes, 1000)
    }

    fn format_bytes_with_base(&self, bytes: u64, base: u64) -> String {
        const UNITS: [&str; 4] = [
            "common.unitKilobyte",
            "common.unitMegabyte",
            "common.unitGigabyte",
            "common.unitTerabyte",
        ];
        if bytes < base {
            return format!(
                "{} {}",
                self.format_uint(bytes),
                self.text("common.unitByte")
            );
        }
        let mut value = bytes as f64;
        let mut unit_index = 0usize;
        loop {
            value /= base as f64;
            if value < base as f64 || unit_index + 1 >= UNITS.len() {
                break;
            }
            unit_index += 1;
        }
        let decimals = if value >= 10.0 { 1 } else { 2 };
        format!(
            "{} {}",
            self.format_fixed(value, decimals),
            self.text(UNITS[unit_index])
        )
    }
}

/// Formats a finite floating-point number with up to `max_fraction_digits`
/// fractional digits using `decimal_sep`, trimming trailing zeros, with
/// half-away-from-zero rounding and no thousands grouping (for editable numeric
/// inputs such as `ui::NumberField`).
pub(crate) fn format_decimal_plain(
    value: f64,
    max_fraction_digits: usize,
    decimal_sep: &str,
) -> String {
    if !value.is_finite() {
        return "0".to_owned();
    }
    let negative = value.is_sign_negative();
    let (int_part, frac_full) = round_decimal_half_away(value.abs(), max_fraction_digits);
    let trimmed = frac_full.trim_end_matches('0');
    let frac_part = (!trimmed.is_empty()).then_some(trimmed);
    let is_zero = int_part.bytes().all(|b| b == b'0')
        && frac_part.is_none_or(|frac| frac.bytes().all(|b| b == b'0'));
    let sign = if negative && !is_zero { "-" } else { "" };
    match frac_part {
        Some(frac) => format!("{sign}{int_part}{decimal_sep}{frac}"),
        None => format!("{sign}{int_part}"),
    }
}

fn format_float(
    value: f64,
    fraction_digits: usize,
    trim_trailing_zeros: bool,
    fmt: NumberFormat,
) -> String {
    if !value.is_finite() {
        return "0".to_owned();
    }
    let negative = value.is_sign_negative();
    let (int_part, frac_full) = round_decimal_half_away(value.abs(), fraction_digits);
    let frac_part = if trim_trailing_zeros {
        let trimmed = frac_full.trim_end_matches('0');
        (!trimmed.is_empty()).then_some(trimmed)
    } else if frac_full.is_empty() {
        None
    } else {
        Some(frac_full.as_str())
    };
    let is_zero = int_part.bytes().all(|b| b == b'0')
        && frac_part.is_none_or(|frac| frac.bytes().all(|b| b == b'0'));
    let grouped = format_grouped_digits(&int_part, fmt);
    let sign = if negative && !is_zero { "-" } else { "" };
    match frac_part {
        Some(frac) => format!("{sign}{grouped}{}{frac}", fmt.decimal),
        None => format!("{sign}{grouped}"),
    }
}

/// Rounds a non-negative finite `f64` using its shortest decimal representation
/// with half-away-from-zero rounding, matching ECMA-402 / `Intl.NumberFormat`
/// (`halfExpand`). Returns `(integer_digits, fraction_digits)`.
fn round_decimal_half_away(abs: f64, fraction_digits: usize) -> (String, String) {
    let scientific = format!("{abs:e}");
    let (mantissa, exp_str) = scientific
        .split_once('e')
        .expect("scientific format contains exponent");
    let exp: i32 = exp_str.parse().unwrap_or(0);
    let digits: Vec<u8> = mantissa
        .bytes()
        .filter(|b| b.is_ascii_digit())
        .map(|b| b - b'0')
        .collect();
    if digits.is_empty() || digits.iter().all(|&d| d == 0) {
        return ("0".to_owned(), "0".repeat(fraction_digits));
    }

    // Number of significant digits from digits[0] down to 10^(-fraction_digits).
    let cut = exp as i64 + 1 + fraction_digits as i64;
    if cut < 0 {
        return ("0".to_owned(), "0".repeat(fraction_digits));
    }
    if cut == 0 {
        if digits[0] >= 5 {
            if fraction_digits == 0 {
                return ("1".to_owned(), String::new());
            }
            let mut frac = "0".repeat(fraction_digits - 1);
            frac.push('1');
            return ("0".to_owned(), frac);
        }
        return ("0".to_owned(), "0".repeat(fraction_digits));
    }

    let keep = cut as usize;
    let round_up = keep < digits.len() && digits[keep] >= 5;
    let mut kept = digits[..keep.min(digits.len())].to_vec();
    if kept.len() < keep {
        kept.resize(keep, 0);
    }
    if round_up {
        let mut carry = 1u8;
        for d in kept.iter_mut().rev() {
            let sum = *d + carry;
            if sum >= 10 {
                *d = sum - 10;
                carry = 1;
            } else {
                *d = sum;
                carry = 0;
                break;
            }
        }
        if carry > 0 {
            kept.insert(0, carry);
        }
    }

    let to_ascii = |slice: &[u8]| -> String { slice.iter().map(|&d| (b'0' + d) as char).collect() };
    if fraction_digits == 0 {
        (to_ascii(&kept), String::new())
    } else if kept.len() <= fraction_digits {
        let mut frac = "0".repeat(fraction_digits - kept.len());
        frac.push_str(&to_ascii(&kept));
        ("0".to_owned(), frac)
    } else {
        let split = kept.len() - fraction_digits;
        (to_ascii(&kept[..split]), to_ascii(&kept[split..]))
    }
}

fn format_grouped_digits(digits: &str, fmt: NumberFormat) -> String {
    if fmt.group.is_empty() || fmt.min_group_digits == 0 || digits.len() < fmt.min_group_digits {
        return digits.to_owned();
    }
    let mut out = String::with_capacity(digits.len() + (digits.len() / 3) * fmt.group.len());
    let first_group = match digits.len() % 3 {
        0 => 3,
        rem => rem,
    };
    out.push_str(&digits[..first_group]);
    let mut pos = first_group;
    while pos < digits.len() {
        out.push_str(fmt.group);
        out.push_str(&digits[pos..pos + 3]);
        pos += 3;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_text_names_the_app_it_means() {
        const NEXT: &str = crate::version::NEXT_NAME;
        const STABLE: &str = "EVB Viewer";
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            for product in [STABLE, NEXT] {
                let strings = Strings::for_product(index, product);
                for key in [
                    "menu.logFileName",
                    "menu.hideApp",
                    "dialogs.defaultViewer.messageNext",
                    "dialogs.defaultViewer.setFailed",
                    "settings.defaultViewerDescription",
                    "settings.defaultViewerAlreadyDefault",
                ] {
                    let text = strings.text(key);
                    assert!(text.contains(product), "{code} {key}: {text}");
                    assert_eq!(text.contains(NEXT), product == NEXT, "{code} {key}: {text}");
                }
                // These are about both apps, whichever of them shows them.
                for key in [
                    "nextImport.movedTitle",
                    "nextImport.completeTitle",
                    "nextImport.sharedDescription",
                    "nextImport.linkedDescription",
                    "nextImport.unfinishedDescription",
                    "updates.successorReadyDescription",
                ] {
                    let text = strings.text(key);
                    let others = text.replacen(NEXT, "", 1);
                    assert!(text.contains(NEXT), "{code} {key}: {text}");
                    assert_eq!(others.matches(STABLE).count(), 1, "{code} {key}: {text}");
                }
                for key in [
                    "nextImport.laterTitle",
                    "nextImport.completeDescription",
                    "nextImport.checkFolder",
                    "nextImport.unreadable",
                    "nextImport.hiddenCopy",
                ] {
                    let text = strings.text(key);
                    assert!(text.contains(NEXT), "{code} {key}: {text}");
                }
                for (key, entry) in strings.entries.iter() {
                    assert!(!entry.to_string().contains("{app}"), "{code} {key}");
                }
            }
        }
    }

    #[test]
    fn every_registered_command_has_a_label_in_every_language() {
        assert_eq!(LANGUAGES.len(), 9);
        assert_eq!(Command::ALL.len(), 29);
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            assert_eq!(language(code), index);
            for command in Command::ALL {
                let (id, key, icon) = command.descriptor();
                assert_ne!(strings.text(key), key, "{code} {id}");
                assert!(icon.starts_with("ph:"));
            }
            for key in super::super::settings::LABELS {
                assert_ne!(strings.text(key), *key, "{code} {key}");
            }
        }
    }

    /// The literal keys `source` hands to `call`, first or after a `cx` argument.
    fn literal_keys<'a>(source: &'a str, call: &str) -> impl Iterator<Item = &'a str> {
        source.split(call).skip(1).filter_map(|rest| {
            let rest = rest.trim_start();
            let rest = rest
                .strip_prefix("cx,")
                .or_else(|| rest.strip_prefix("&cx,"))
                .unwrap_or(rest);
            let (key, _) = rest.trim_start().strip_prefix('"')?.split_once('"')?;
            is_key(key).then_some(key)
        })
    }

    fn is_key(text: &str) -> bool {
        text.contains('.')
            && ![".json", ".asar"].iter().any(|end| text.ends_with(end))
            && text.split('.').all(|part| {
                !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
    }

    /// Every other quoted text in `source` that reads as a key of one of `namespaces`.
    fn keys_of_a_namespace<'a>(
        source: &'a str,
        namespaces: &std::collections::HashSet<&str>,
    ) -> impl Iterator<Item = &'a str> {
        source
            .lines()
            .flat_map(|line| line.split('"'))
            .filter(|text| {
                is_key(text) && namespaces.contains(text.split('.').next().unwrap_or_default())
            })
    }

    #[test]
    fn a_full_disk_of_the_app_does_not_ask_to_save_first() {
        use crate::engine::{Error, UserReason};
        let folder = "/app/data";
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            let save = strings
                .text("errors.workspace.recoveryProtectionHint")
                .replace("{fileName}", "\u{2068}Book.pdf\u{2069}");
            let full =
                Error::new("app-disk-full", "").with_reason(UserReason::AppDiskFull(folder.into()));
            let text = strings.unprotected_edits(&full, "Book.pdf".into());
            assert!(text.contains(folder), "{code}: {text}");
            assert!(!text.contains(&save), "{code}: {text}");
            let other = strings.unprotected_edits(&Error::new("io", ""), "Book.pdf".into());
            assert_eq!(other, save, "{code}");
        }
    }

    #[test]
    fn localized_error_notices_have_all_catalogues_and_typed_substitutions() {
        use crate::engine::UserReason;
        let reasons = [
            UserReason::AnnotationGone,
            UserReason::ReadOnlyLabel,
            UserReason::LockedNote,
            UserReason::LockedReply,
            UserReason::IncompleteThread,
            UserReason::FreeTextEmpty,
            UserReason::TextBoxMoved,
            UserReason::FreeTextDraftKept,
            UserReason::InkTooShort,
            UserReason::InkTooComplex,
            UserReason::MarkupFragments(128),
            UserReason::ImageFormat,
            UserReason::ImageTooLarge,
            UserReason::ImageHtml,
            UserReason::ImageBytesMissing,
            UserReason::ImageDamaged,
            UserReason::PictureUnwritable {
                page: 3,
                width: 640,
                height: 480,
            },
            UserReason::FinishNote,
            UserReason::FinishPicture,
            UserReason::FinishPageOperation,
            UserReason::PictureKept,
            UserReason::PictureLost(3),
            UserReason::DocumentNotEditable,
            UserReason::HistoryBusy,
            UserReason::HistoryAfterSave,
            UserReason::HistoryFileChanged,
            UserReason::SignedOriginal,
            UserReason::SaveReadingAnnotations,
            UserReason::AnnotationsUnreadable,
            UserReason::BookmarkDepth(128),
            UserReason::RecoveryNoteTooLong,
            UserReason::OutputNameTaken,
            UserReason::PublicationUncertain,
            UserReason::AppDiskFull("/app/data".into()),
            UserReason::TemporaryDiskFull("/tmp".into()),
            UserReason::SaveUnknown("/app/data".into()),
            UserReason::ChangeUncertain,
            UserReason::CapturePixels(4096),
            UserReason::CaptureMiB(16),
        ];
        let mut pages = crate::selection::copy::ProblemPages::default();
        for page in [1, 3, 4] {
            pages.add(page);
        }
        let notices = reasons
            .iter()
            .map(NoticeText::for_reason)
            .chain([
                NoticeText::Key("errors.annotation.update"),
                NoticeText::Key("errors.annotation.history"),
                NoticeText::Key("errors.annotation.draftKept"),
                NoticeText::Key("errors.annotation.bookmarks"),
                NoticeText::Key("errors.annotation.pageLabels"),
                NoticeText::Key("errors.annotation.notePageUnavailable"),
                NoticeText::Key("errors.annotation.previewFailed"),
                NoticeText::Key("errors.file.onlineOnly"),
                NoticeText::Key("errors.file.partDownloadFailed"),
                NoticeText::Key("errors.disk.appFull"),
                NoticeText::Key("errors.disk.full"),
                NoticeText::Key("errors.disk.temporaryFull"),
                NoticeText::Key("errors.save.signedOriginal"),
                NoticeText::Key("errors.save.incompleteOriginal"),
                NoticeText::Key("errors.save.nameTaken"),
                NoticeText::Key("errors.save.reservedTarget"),
                NoticeText::Key("errors.save.chooseName"),
                NoticeText::Key("errors.save.noPendingEdits"),
                NoticeText::Key("errors.save.reopenFailed"),
                NoticeText::Key("errors.save.savedUnacknowledged"),
                NoticeText::Key("errors.save.savedUnadopted"),
                NoticeText::Key("errors.save.savedLostRights"),
                NoticeText::Key("errors.save.savedWithoutRecovered"),
                NoticeText::Key("errors.file.renderFailedDescription"),
                NoticeText::Key("errors.file.renderEngineSilent"),
                NoticeText::Key("errors.file.renderIncomplete"),
                NoticeText::Key("errors.save.nativeFailure"),
                NoticeText::Key("errors.save.publicationNotWritten"),
                NoticeText::Key("errors.file.openDescription"),
                NoticeText::Key("print.failed"),
                NoticeText::FileName("errors.save.savedOtherKept", "sample.pdf".into()),
                NoticeText::FileName(
                    "errors.workspace.recoveryProtectionHint",
                    "sample.pdf".into(),
                ),
                NoticeText::FileName(
                    "errors.workspace.pagesMissingDescription",
                    "sample.pdf".into(),
                ),
                NoticeText::Key("errors.file.renderMemoryTiles"),
                NoticeText::Key("errors.file.renderUndrawnTiles"),
                NoticeText::Key("errors.save.otherFailure"),
                NoticeText::Unchanged("errors.pageOps.delete"),
                NoticeText::EditsOpen("errors.save.otherFailure"),
                NoticeText::Key("errors.save.tooLarge"),
                NoticeText::Key("errors.save.fileChanged"),
                NoticeText::Key("errors.save.workingCopyGone"),
                NoticeText::CopyPages("errors.copy.partial", pages.clone(), 7),
                NoticeText::CopyPages("errors.copy.unreadable", pages.clone(), 7),
                NoticeText::Key("errors.copy.notLoaded"),
                NoticeText::Key("errors.copy.truncated"),
                NoticeText::CopyPages("errors.copy.partialTotal", pages, 7),
                NoticeText::Key("errors.copy.failed"),
                NoticeText::Key("errors.capture.failed"),
                NoticeText::Key("errors.search.reopen"),
                NoticeText::Key("errors.export.documentChanged"),
            ])
            .collect::<Vec<_>>();
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            assert!(
                strings
                    .text("errors.pageOps.uncertain")
                    .contains(strings.text("pageOps.extractPages")),
                "{code}: the advice names the command as the menu does"
            );
            for notice in &notices {
                let rendered = notice.render(&strings);
                assert!(
                    !rendered.trim().is_empty() && rendered != notice.key(),
                    "{code}: {}",
                    notice.key()
                );
                assert!(
                    !rendered.contains("{fileName}")
                        && !rendered.contains("{limit}")
                        && !rendered.contains("{path}")
                        && !rendered.contains("{page}")
                        && !rendered.contains("{pages}")
                        && !rendered.contains("{count}")
                        && !rendered.contains("{total}"),
                    "{code}: {}",
                    notice.key()
                );
            }
        }
    }

    /// An error says what could not be done, in one form of words for the whole app.
    #[test]
    fn no_english_error_starts_with_failed_to_or_unable_to() {
        let strings = Strings::new(language("en"));
        let old = strings
            .entries
            .iter()
            .filter(|(_, value)| {
                value.as_str().is_some_and(|text| {
                    text.starts_with("Failed to") || text.starts_with("Unable to")
                })
            })
            .map(|(key, _)| key)
            .collect::<Vec<_>>();
        assert!(old.is_empty(), "{old:?}");
    }

    #[test]
    fn every_literal_key_in_the_sources_is_in_the_english_catalogue() {
        let strings = Strings::new(language("en"));
        let namespaces: std::collections::HashSet<&str> = strings
            .entries
            .keys()
            .filter_map(|key| Some(key.split_once('.')?.0))
            .collect();
        let mut folders = vec![std::path::PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src"
        ))];
        let mut missing = Vec::new();
        let mut checked = 0;
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                if path.extension().is_none_or(|extension| extension != "rs") {
                    continue;
                }
                let source = std::fs::read_to_string(&path).unwrap();
                // A plural message has no plain text, so `text` needs a string.
                for key in literal_keys(&source, "text(") {
                    checked += 1;
                    if !strings.entries.get(key).is_some_and(Value::is_string) {
                        missing.push(format!("{}: text {key}", path.display()));
                    }
                }
                for key in literal_keys(&source, "count(") {
                    checked += 1;
                    if !strings.entries.contains_key(key) {
                        missing.push(format!("{}: count {key}", path.display()));
                    }
                }
                // A key can also reach the catalogue through a table or a helper of its own.
                // Only the window's own code: elsewhere tools and stored settings have dotted names.
                let draws = path.to_str().is_some_and(|path| {
                    (path.contains("src/shell") || path.contains("src/viewport"))
                        && !path.contains("viewport/agent")
                });
                for key in keys_of_a_namespace(&source, &namespaces) {
                    checked += 1;
                    if draws && !strings.entries.contains_key(key) {
                        missing.push(format!("{}: literal {key}", path.display()));
                    }
                }
            }
        }
        assert!(checked > 400, "only {checked} keys found");
        assert!(missing.is_empty(), "{missing:#?}");
    }

    #[test]
    fn preserve_brazilian_portuguese_and_match_the_base_locale_otherwise() {
        assert_eq!(language("PT_br"), language("pt-BR"));
        assert_ne!(language("pt-BR"), language("pt"));
        assert_eq!(language("pt-PT"), language("pt"));
        assert_eq!(language("zz-XX"), language("en"));
        let ru = Strings::new(language("ru"));
        let files = |n| {
            ru.count("externalDocuments.openSupported", n)
                .replace(&n.to_string(), "")
        };
        assert_eq!(files(1), files(21));
        assert_ne!(files(2), files(12));
    }

    #[test]
    fn counts_follow_locale_without_changing_other_digits() {
        let en = Strings::new(language("en"));
        assert_eq!(en.count("optimizePdf.summary.pages", 1234), "1,234 pages");
        assert_eq!(en.count("equalizeSizes.pageCountMany", 1234), "1,234 pages");
        assert_eq!(
            en.count("print.summary", 1234),
            "Printing 1,234 pages with {layout} and {orientation} orientation."
        );
        let mut ru = Strings::new(language("ru"));
        Arc::make_mut(&mut ru.entries).insert(
            "test".into(),
            serde_json::json!({
                "forms": { "one": "one {count} #1001", "other": "other {count} #1001" }
            }),
        );
        assert_eq!(ru.count("test", 1001), "one 1\u{a0}001 #1001");
    }

    #[test]
    fn format_bytes_matches_stables_intl_rules_in_every_locale() {
        let cases: &[(&str, &str, &str, &str, &str, &str)] = &[
            // (code, 512, 1023, 1638 (~1.60 KB), 12 KiB, 2 MiB)
            ("en", "512 B", "1,023 B", "1.60 KB", "12.0 KB", "2.00 MB"),
            (
                "ru",
                "512 Б",
                "1\u{a0}023 Б",
                "1,60 КБ",
                "12,0 КБ",
                "2,00 МБ",
            ),
            (
                "fr",
                "512 o",
                "1\u{202f}023 o",
                "1,60 Ko",
                "12,0 Ko",
                "2,00 Mo",
            ),
            ("de", "512 B", "1.023 B", "1,60 KB", "12,0 KB", "2,00 MB"),
            ("es", "512 B", "1023 B", "1,60 KB", "12,0 KB", "2,00 MB"),
            ("it", "512 B", "1023 B", "1,60 KB", "12,0 KB", "2,00 MB"),
            ("pt", "512 B", "1.023 B", "1,60 KB", "12,0 KB", "2,00 MB"),
            ("pt-BR", "512 B", "1.023 B", "1,60 KB", "12,0 KB", "2,00 MB"),
            ("nl", "512 B", "1.023 B", "1,60 KB", "12,0 KB", "2,00 MB"),
        ];
        assert_eq!(cases.len(), LANGUAGES.len());
        for &(code, b512, b1023, kb16, kb12, mb2) in cases {
            let strings = Strings::new(language(code));
            assert_eq!(strings.format_bytes(512), b512, "{code} 512");
            assert_eq!(strings.format_bytes(1023), b1023, "{code} 1023");
            assert_eq!(strings.format_bytes(1638), kb16, "{code} 1638");
            assert_eq!(strings.format_bytes(12 * 1024), kb12, "{code} 12 KiB");
            assert_eq!(strings.format_bytes(2 * 1024 * 1024), mb2, "{code} 2 MiB");
        }
        // Large TB values group in Spanish/Italian once 5 integer digits are reached,
        // matching Intl.NumberFormat(locale).
        let tb = 1024_u64.pow(4);
        assert_eq!(
            Strings::new(language("es")).format_bytes(10_000 * tb),
            "10.000,0 TB"
        );
        assert_eq!(
            Strings::new(language("en")).format_bytes(1_234 * tb),
            "1,234.0 TB"
        );
        assert_eq!(
            Strings::new(language("ru")).format_bytes(1_234 * tb),
            "1\u{a0}234,0 ТБ"
        );
    }

    #[test]
    fn format_numbers_and_percents_match_stables_intl_rules_in_every_locale() {
        let cases: &[(&str, &str, &str, &str, &str, &str, &str)] = &[
            // (code, decimal_sep, int 1234, int 12345, decimal -1234.50, fixed 12.5/2, percent 50)
            ("en", ".", "1,234", "12,345", "-1,234.5", "12.50", "50%"),
            (
                "ru",
                ",",
                "1\u{a0}234",
                "12\u{a0}345",
                "-1\u{a0}234,5",
                "12,50",
                "50\u{a0}%",
            ),
            (
                "fr",
                ",",
                "1\u{202f}234",
                "12\u{202f}345",
                "-1\u{202f}234,5",
                "12,50",
                "50\u{a0}%",
            ),
            (
                "de",
                ",",
                "1.234",
                "12.345",
                "-1.234,5",
                "12,50",
                "50\u{a0}%",
            ),
            ("es", ",", "1234", "12.345", "-1234,5", "12,50", "50\u{a0}%"),
            ("it", ",", "1234", "12.345", "-1234,5", "12,50", "50%"),
            ("pt", ",", "1.234", "12.345", "-1.234,5", "12,50", "50%"),
            ("pt-BR", ",", "1.234", "12.345", "-1.234,5", "12,50", "50%"),
            ("nl", ",", "1.234", "12.345", "-1.234,5", "12,50", "50%"),
        ];
        assert_eq!(cases.len(), LANGUAGES.len());
        for &(code, sep, i4, i5, dec, fixed, pct) in cases {
            let strings = Strings::new(language(code));
            assert_eq!(strings.decimal_separator(), sep, "{code} sep");
            assert_eq!(strings.format_uint(1_234), i4, "{code} uint4");
            assert_eq!(strings.format_uint(12_345), i5, "{code} uint5");
            assert_eq!(strings.format_int(-1_234), format!("-{i4}"), "{code} int");
            assert_eq!(strings.format_decimal(-1_234.50, 2), dec, "{code} dec");
            assert_eq!(strings.format_fixed(12.5, 2), fixed, "{code} fixed");
            assert_eq!(strings.format_percent(50), pct, "{code} pct");
        }
        let de = Strings::new(language("de"));
        assert_eq!(de.format_decimal(-0.001, 2), "0");
        assert_eq!(de.format_fixed(-0.001, 1), "0,0");
        assert_eq!(de.format_decimal(12.0, 2), "12");
        assert_eq!(de.format_decimal(9.99, 1), "10");
        assert_eq!(de.format_decimal(f64::NAN, 1), "0");
        assert_eq!(de.format_percent_fixed(2.0, 1), "2,0\u{a0}%");

        // Exact ties round away from zero (Intl.NumberFormat halfExpand),
        // matching Node's Intl.NumberFormat rather than Rust's ties-to-even.
        let en = Strings::new(language("en"));
        assert_eq!(en.format_fixed(0.5, 0), "1");
        assert_eq!(en.format_fixed(12.5, 0), "13");
        assert_eq!(en.format_fixed(12.25, 1), "12.3");
        assert_eq!(en.format_fixed(1.125, 2), "1.13");
        assert_eq!(en.format_fixed(-0.5, 0), "-1");
        assert_eq!(en.format_fixed(-12.25, 1), "-12.3");
        assert_eq!(en.format_fixed(1.005, 2), "1.01");
        assert_eq!(en.format_fixed(1.0049999999999997, 2), "1.00");
        assert_eq!(en.format_fixed(0.005, 2), "0.01");
        assert_eq!(en.format_fixed(0.05, 2), "0.05");
        assert_eq!(en.format_fixed(0.095, 2), "0.10");
        // format_bytes inherits half-away-from-zero (12.25 KiB = 12,544 B -> 12.3 KB).
        assert_eq!(en.format_bytes(12_544), "12.3 KB");
    }

    #[test]
    fn portuguese_zero_uses_other_unless_explicit_zero_differs() {
        let pt = Strings::new(language("pt"));
        assert_eq!(pt.count("combinePdf.fileCount", 0), "0 ficheiros");
        assert_eq!(pt.count("combinePdf.fileCount", 1), "1 ficheiro");
        assert_eq!(pt.count("ocr.allPages", 0), "0 páginas");

        let pt_br = Strings::new(language("pt-BR"));
        assert_eq!(pt_br.count("combinePdf.fileCount", 0), "0 arquivos");
        assert_eq!(pt_br.count("combinePdf.fileCount", 1), "1 arquivo");
        assert_eq!(pt_br.count("ocr.allPages", 0), "0 páginas");

        let fr = Strings::new(language("fr"));
        assert_eq!(fr.count("combinePdf.fileCount", 0), "0 fichier");
        assert_eq!(fr.count("combinePdf.fileCount", 1), "1 fichier");
        assert_eq!(fr.count("combinePdf.fileCount", 2), "2 fichiers");
    }
}
