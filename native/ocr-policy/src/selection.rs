use super::*;

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Visibility {
    pub evb_ocr_layer: bool,
    pub painted_text: bool,
    pub hidden_text: bool,
    pub uncertain: Option<String>,
    pub unsupported: Option<String>,
    pub image_coverage: f64,
    #[serde(skip)]
    pub uncovered_scan: bool,
    #[serde(skip)]
    pub replacement_text: Option<String>,
    pub bitonal_image_coverage: f64,
}

impl Visibility {
    fn foreign(&self) -> bool {
        !self.evb_ocr_layer && self.hidden_text && !self.painted_text && self.uncertain.is_none()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Policy {
    MissingOnly,
    ReplaceEvb,
    ReplaceAll,
}

impl Policy {
    fn name(self) -> &'static str {
        match self {
            Self::MissingOnly => "missing-only",
            Self::ReplaceEvb => "replace-evb",
            Self::ReplaceAll => "replace-all",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Classification {
    NoText,
    NativeText,
    ForeignHiddenOcr,
    EvbCurrentGeneration,
}

impl Classification {
    pub fn should_ocr(
        self,
        policy: Policy,
        visibility: &Visibility,
        text: &str,
        languages: &[String],
    ) -> bool {
        match self {
            Self::NoText => true,
            Self::ForeignHiddenOcr => {
                visibility.evb_ocr_layer
                    || policy == Policy::ReplaceAll
                    || policy == Policy::MissingOnly && !usable(text, languages)
            }
            Self::NativeText => false,
            Self::EvbCurrentGeneration => policy != Policy::MissingOnly,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::NoText => "no-text",
            Self::NativeText => "native-text",
            Self::ForeignHiddenOcr => "foreign-hidden-ocr",
            Self::EvbCurrentGeneration => "evb-current-generation",
        }
    }
}

fn usable(text: &str, languages: &[String]) -> bool {
    let letters = text.chars().any(letter);
    if letters
        && languages.iter().any(|s| Script::language(s).is_some())
        && !text.chars().any(|c| Script::of(c).is_some())
    {
        return false;
    }
    let mut count = 0;
    let mut short = 0;
    let mut long = 0;
    for token in text
        .split(|c| !letter(c) && !number(c) && !mark(c))
        .filter(|s| !s.is_empty())
    {
        let len = token.chars().filter(|&c| !mark(c)).count();
        count += 1;
        short += usize::from(len <= 1);
        long += usize::from(len >= 3);
    }
    if !letters {
        // Numbers alone are a readable page only when they are most of it.
        let numbers = text.chars().filter(|&c| number(c)).count();
        let visible = text
            .chars()
            .filter(|&c| !c.is_whitespace() && !mark(c))
            .count();
        return numbers > 0 && numbers * 2 >= visible;
    }
    short * 5 < count * 3 && (long >= 2 || count == 1 || count == 2 && long > 0)
}

pub fn classify(text: &str, v: &Visibility, languages: &[String]) -> Classification {
    use Classification::*;
    if v.evb_ocr_layer {
        return if !v.hidden_text && usable(text, languages) {
            EvbCurrentGeneration
        } else {
            ForeignHiddenOcr
        };
    }
    classify_print(text, v)
}

fn classify_print(text: &str, v: &Visibility) -> Classification {
    use Classification::*;
    let n: usize = text
        .chars()
        .filter(|&c| !c.is_whitespace() && c != '\u{feff}')
        .map(char::len_utf16)
        .sum();
    if n == 0 {
        return NoText;
    }
    if v.foreign() {
        return ForeignHiddenOcr;
    }
    if v.painted_text
        && !v.hidden_text
        && v.uncertain.is_none()
        && ((v.bitonal_image_coverage >= 0.15 && n <= 40) || (v.image_coverage >= 0.45 && n <= 300))
    {
        NoText
    } else {
        NativeText
    }
}

/// Whether a page is recognized. `unreadable` is the number of characters of
/// its existing text that have no known meaning, when that text is incomplete.
pub fn recognizes(
    policy: Policy,
    v: &Visibility,
    text: &str,
    unreadable: Option<usize>,
    languages: &[String],
) -> bool {
    let class = classify(text, v, languages);
    if v.uncovered_scan && v.uncertain.is_none()
        || class.should_ocr(policy, v, text, languages)
        || policy == Policy::ReplaceAll && v.hidden_text && v.uncertain.is_none()
    {
        return true;
    }
    let Some(unreadable) = unreadable.filter(|_| !v.evb_ocr_layer) else {
        return false;
    };
    // Spaces are often the only characters without a meaning, about one in six,
    // so only a larger share says that words are lost.
    let readable = text.chars().filter(|c| !c.is_whitespace()).count();
    let good = unreadable * 3 <= readable && usable(text, languages);
    match (class, policy) {
        (Classification::NativeText, Policy::ReplaceAll) => true,
        (Classification::ForeignHiddenOcr, Policy::ReplaceEvb) => false,
        _ => !good,
    }
}

/// Whether words that stay on the page must be known before OCR adds its own.
/// Incomplete text may stay without being reported as painted, unless it is
/// the hidden layer that OCR replaces.
pub fn needs_boxes(v: &Visibility, unreadable: Option<usize>) -> bool {
    v.painted_text || unreadable.is_some() && !v.evb_ocr_layer && !v.foreign()
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub page_number: u32,
    pub languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub painted_text_boxes: Vec<Rect>,
    /// The boxes can cover single letters of words nobody can read whole.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partly_readable: bool,
    #[serde(skip)]
    pub picture_only: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionInput {
    pub pages: Vec<Request>,
    pub supersession_policy: Policy,
    pub visibility: HashMap<u32, Visibility>,
    pub texts: HashMap<u32, String>,
    /// Pages in `texts` with more text than can be read, see [`recognizes`].
    #[serde(default)]
    pub unreadable: HashMap<u32, usize>,
    #[serde(default)]
    pub text_boxes: HashMap<u32, Vec<Rect>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    pub page_number: u32,
    pub severity: &'static str,
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Selection {
    pub pages: Vec<Request>,
    pub warnings: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
}

/// A missing probe is distinct from successfully reading an empty string.
pub fn select(mut input: SelectionInput) -> Selection {
    let policy = input.supersession_policy;
    let name = policy.name();
    let mut out = Selection::default();
    let mut spans: Vec<(u32, u32, &str, String)> = vec![];
    for mut page in input.pages {
        let n = page.page_number;
        let default = Visibility::default();
        let v = input.visibility.get(&n).unwrap_or(&default);
        let mut schedule = false;
        let mut info = false;
        let unsupported =
            |reason: &str| format!("its existing text cannot be replaced safely ({reason})");
        let detail = if let Some(text) = input.texts.get(&n) {
            let unreadable = input.unreadable.get(&n).copied();
            // A damaged font or unresolved form can leave neither words nor
            // boxes. Only counted unmapped glyphs establish what OCR can add.
            if policy == Policy::MissingOnly
                && text.trim().is_empty()
                && (unreadable == Some(0) || v.uncertain.is_some())
            {
                unsupported("the page could not be inspected completely")
            } else if !recognizes(policy, v, text, unreadable, &page.languages) {
                if unreadable.is_some() && !v.evb_ocr_layer {
                    format!("part of its existing text cannot be read, and the readable part was kept under {name} policy")
                } else {
                    info = true;
                    let class = classify(text, v, &page.languages);
                    format!("classified {} under {name} policy", class.name())
                }
            } else if let Some(reason) = &v.unsupported {
                unsupported(reason)
            } else if needs_boxes(v, unreadable) {
                let reason = match input.text_boxes.remove(&n) {
                    None => "was unavailable",
                    Some(b) if b.is_empty() && text.contains(char::is_alphanumeric) => {
                        "returned no word boxes"
                    }
                    Some(b) => {
                        if !b.is_empty() {
                            page.painted_text_boxes = b;
                            page.partly_readable = unreadable.is_some();
                            if let Some(print) = v
                                .replacement_text
                                .as_deref()
                                .or(v.uncovered_scan.then_some(text))
                            {
                                let class = classify_print(print, v);
                                page.picture_only = matches!(class, Classification::NativeText);
                            }
                        }
                        out.pages.push(page);
                        continue;
                    }
                };
                format!("visible painted text could not be deduplicated safely (painted-text geometry probe {reason})")
            } else {
                out.pages.push(page);
                continue;
            }
        } else {
            let can = match policy {
                Policy::ReplaceAll => true,
                Policy::ReplaceEvb => v.evb_ocr_layer,
                Policy::MissingOnly => v.evb_ocr_layer && v.hidden_text || v.foreign(),
            };
            if let Some(reason) = v.unsupported.as_deref().filter(|_| can) {
                unsupported(reason)
            } else {
                schedule = can && !v.painted_text && v.uncertain.is_none();
                format!("existing-text probe was unavailable under {name} policy")
            }
        };
        let action = if schedule {
            out.pages.push(page);
            "Scheduled"
        } else {
            out.diagnostics.push(Diagnostic {
                page_number: n,
                code: "OCR_EXISTING_TEXT_SKIPPED",
                severity: if info { "info" } else { "warning" },
                message: format!("Skipped page {n}: {detail}"),
            });
            "Skipped"
        };
        if !info {
            if let Some((_, end, a, d)) = spans.last_mut() {
                if end.checked_add(1) == Some(n) && *a == action && *d == detail {
                    *end = n;
                    continue;
                }
            }
            spans.push((n, n, action, detail));
        }
    }
    out.warnings = spans
        .into_iter()
        .map(|(a, b, action, d)| {
            if a == b {
                format!("{action} page {a}: {d}")
            } else {
                format!("{action} pages {a}-{b}: {d}")
            }
        })
        .collect();
    out
}
