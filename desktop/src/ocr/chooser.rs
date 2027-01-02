//! What the OCR dialog chooses (section 11.1 item 2): pages, one to four languages in order, the
//! existing-text policy and recognition options. Ported from `ocrPopupLanguagePicker.ts`,
//! `ocrPopupSettings.ts`, `useOcrPopupPresenter.ts` and `parsePageRange.ts`.
//!
//! The first language is primary: it guides layout and reading order, and the order is passed
//! to the engine unchanged. Codes are registry codes; a translated name is only ever a label.
use super::{
    models::State,
    registry::{self, LANGUAGES, MAX_LANGUAGES_PER_PAGE, NAME_ORDER},
};
use crate::{page_range, shell::catalog::Strings};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageRange {
    All,
    Current,
    Custom,
}

/// The order the dialog offers them in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    ReplaceAll,
    ReplaceEvb,
    MissingOnly,
}

impl Policy {
    pub const ALL: [Self; 3] = [Self::ReplaceAll, Self::ReplaceEvb, Self::MissingOnly];

    pub fn id(self) -> &'static str {
        match self {
            Self::ReplaceAll => "replace-all",
            Self::ReplaceEvb => "replace-evb",
            Self::MissingOnly => "missing-only",
        }
    }

    pub fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::ReplaceAll => (
                "ocr.supersession.options.replace-all",
                "ocr.supersession.help.replace-all",
            ),
            Self::ReplaceEvb => (
                "ocr.supersession.options.replace-evb",
                "ocr.supersession.help.replace-evb",
            ),
            Self::MissingOnly => (
                "ocr.supersession.options.missing-only",
                "ocr.supersession.help.missing-only",
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    Balanced,
    Accurate,
    PoorScan,
}

impl Quality {
    pub const ALL: [Self; 3] = [Self::Balanced, Self::Accurate, Self::PoorScan];

    pub fn id(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Accurate => "accurate",
            Self::PoorScan => "poor-scan",
        }
    }

    pub fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Balanced => (
                "ocr.qualityProfile.options.balanced",
                "ocr.qualityProfile.help.balanced",
            ),
            Self::Accurate => (
                "ocr.qualityProfile.options.accurate",
                "ocr.qualityProfile.help.accurate",
            ),
            Self::PoorScan => (
                "ocr.qualityProfile.options.poor-scan",
                "ocr.qualityProfile.help.poor-scan",
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preprocessing {
    Off,
    Clean,
}

impl Preprocessing {
    pub const ALL: [Self; 2] = [Self::Off, Self::Clean];

    pub fn id(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Clean => "clean",
        }
    }

    pub fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Off => (
                "ocr.preprocessing.options.off",
                "ocr.preprocessing.help.off",
            ),
            Self::Clean => (
                "ocr.preprocessing.options.clean",
                "ocr.preprocessing.help.clean",
            ),
        }
    }
}

/// Tesseract page segmentation: automatic, or the two modes the dialog offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Segmentation {
    Auto,
    SingleBlock,
    SparseText,
}

impl Segmentation {
    pub const ALL: [Self; 3] = [Self::Auto, Self::SingleBlock, Self::SparseText];

    pub fn mode(self) -> Option<u8> {
        match self {
            Self::Auto => None,
            Self::SingleBlock => Some(6),
            Self::SparseText => Some(11),
        }
    }

    pub fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Auto => (
                "ocr.pageSegmentation.options.auto",
                "ocr.pageSegmentation.help.auto",
            ),
            Self::SingleBlock => (
                "ocr.pageSegmentation.options.singleBlock",
                "ocr.pageSegmentation.help.singleBlock",
            ),
            Self::SparseText => (
                "ocr.pageSegmentation.options.sparseText",
                "ocr.pageSegmentation.help.sparseText",
            ),
        }
    }
}

/// One option after another, wrapping, for a row that steps through its values.
pub fn step<T: Copy + PartialEq>(all: &[T], current: T, delta: isize) -> T {
    let at = all.iter().position(|item| *item == current).unwrap_or(0) as isize;
    all[(at + delta).rem_euclid(all.len() as isize) as usize]
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub page_range: PageRange,
    pub custom: String,
    /// Registry codes in recognition order; the first is primary.
    pub languages: Vec<&'static str>,
    pub quality: Quality,
    pub preprocessing: Preprocessing,
    pub segmentation: Segmentation,
    pub policy: Policy,
}

impl Default for Settings {
    /// `useOcr`'s defaults: all pages, English, balanced, no preprocessing, automatic layout, and
    /// Replace existing OCR, which choosing in the dialog acknowledges.
    fn default() -> Self {
        Self {
            page_range: PageRange::All,
            custom: String::new(),
            languages: vec!["eng"],
            quality: Quality::Balanced,
            preprocessing: Preprocessing::Off,
            segmentation: Segmentation::Auto,
            policy: Policy::ReplaceAll,
        }
    }
}

/// Where the reader asked to start OCR: the pages to read, with their order kept by the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pages {
    All {
        count: u32,
    },
    /// Merged, ascending, 1-based inclusive ranges.
    Ranges(Vec<(u32, u32)>),
}

impl Pages {
    pub fn count(&self) -> u32 {
        match self {
            Self::All { count } => *count,
            Self::Ranges(ranges) => ranges.iter().map(|(a, b)| b - a + 1).sum(),
        }
    }

    pub fn sample(&self) -> Option<[u32; 2]> {
        let n = self.count();
        if n < 2 {
            return None;
        }
        let i = (n - 1) / 3;
        Some([
            self.numbers().nth(i as usize)?,
            self.numbers().nth((n - 1 - i) as usize)?,
        ])
    }

    pub fn numbers(&self) -> impl Iterator<Item = u32> + use<> {
        let ranges = match self {
            Self::All { count } => vec![(1, *count)],
            Self::Ranges(ranges) => ranges.clone(),
        };
        ranges.into_iter().flat_map(|(first, last)| first..=last)
    }
}

/// A typed comma list as merged ranges, `None` unless every part is a page or an ascending span
/// within the document (`findOcrCustomRangeProblem`).
pub fn custom_pages(text: &str, total: u32) -> Option<Pages> {
    let ranges = text
        .split(',')
        .map(|part| page_range::ends(part, total).filter(|(first, last)| first <= last))
        .collect::<Option<Vec<_>>>()?;
    Some(Pages::Ranges(page_range::merge_ranges(ranges)))
}

/// `pages` as a reader types them.
pub fn page_list(pages: impl IntoIterator<Item = u32>) -> String {
    page_range::format_runs(page_range::runs(pages), "-", ", ", |n| n.to_string())
}

impl Settings {
    /// D28: custom pages go to the engine as merged ranges, not a page list.
    pub fn pages(&self, current: u32, total: u32) -> Option<Pages> {
        if total == 0 {
            return None;
        }
        match self.page_range {
            PageRange::All => Some(Pages::All { count: total }),
            PageRange::Current => (1..=total)
                .contains(&current)
                .then(|| Pages::Ranges(vec![(current, current)])),
            PageRange::Custom => custom_pages(&self.custom, total),
        }
    }

    /// `toggleLanguageSelection`: the last language stays; at most four.
    pub fn toggle(&mut self, code: &'static str) {
        if let Some(at) = self.languages.iter().position(|c| *c == code) {
            if self.languages.len() > 1 {
                self.languages.remove(at);
            }
        } else if self.languages.len() < MAX_LANGUAGES_PER_PAGE
            && registry::language(code).is_some()
        {
            self.languages.push(code);
        }
    }

    /// `promoteOcrPrimaryLanguage`: moves a selected language first, keeping the others in order.
    pub fn promote(&mut self, code: &'static str) {
        if let Some(at) = self.languages.iter().position(|c| *c == code) {
            let code = self.languages.remove(at);
            self.languages.insert(0, code);
        }
    }

    /// `resolveQualityProfileSettings`: Poor scan brings scan cleanup, leaving it takes it back.
    pub fn set_quality(&mut self, quality: Quality) {
        if quality == Quality::PoorScan && self.preprocessing == Preprocessing::Off {
            self.preprocessing = Preprocessing::Clean;
        } else if self.quality == Quality::PoorScan
            && quality != Quality::PoorScan
            && self.preprocessing == Preprocessing::Clean
        {
            self.preprocessing = Preprocessing::Off;
        }
        self.quality = quality;
    }

    /// Use defaults on the options page.
    pub fn reset_options(&mut self) {
        let defaults = Self::default();
        self.quality = defaults.quality;
        self.preprocessing = defaults.preprocessing;
        self.segmentation = defaults.segmentation;
    }

    /// `languageDownloadCount`: selected languages whose run would download a model, counting the
    /// early-print models a Latin-only selection reads.
    pub fn download_count(&self, state: &dyn Fn(&'static str) -> State) -> usize {
        let early = self.languages.iter().all(|code| registry::is_latin(code));
        self.languages
            .iter()
            .filter(|code| {
                matches!(
                    language_state(code, state),
                    State::Missing | State::Unreadable
                ) || (early
                    && matches!(
                        early_print_state(code, state),
                        Some(State::Missing | State::Unreadable)
                    ))
            })
            .count()
    }

    /// The size of the model files such a run would download.
    pub fn download_bytes(&self, state: &dyn Fn(&'static str) -> State) -> u64 {
        let mut models = registry::with_sublanguages(self.languages.iter().copied());
        if self.languages.iter().all(|code| registry::is_latin(code)) {
            for code in &self.languages {
                for early in registry::early_print_models(code).iter().copied() {
                    if !models.contains(&early) {
                        models.push(early);
                    }
                }
            }
        }
        models
            .into_iter()
            .filter(|&code| matches!(state(code), State::Missing | State::Unreadable))
            .filter_map(registry::model)
            .map(|model| model.bytes)
            .sum()
    }

    /// The Languages row: two names, or the primary and how many more.
    pub fn summary(&self, strings: &Strings) -> String {
        let names: Vec<_> = self
            .languages
            .iter()
            .map(|code| name(code, strings))
            .collect();
        if names.len() > 2 {
            format!("{} + {}", names[0], names.len() - 1)
        } else {
            names.join(", ")
        }
    }

    /// The Options row: the mode, and the other options that are not at their default.
    pub fn options_summary(&self, strings: &Strings) -> String {
        let mut parts = vec![strings.text(self.quality.label().0).to_owned()];
        if self.preprocessing != Preprocessing::Off {
            parts.push(strings.text(self.preprocessing.label().0).to_owned());
        }
        if self.segmentation != Segmentation::Auto {
            parts.push(strings.text(self.segmentation.label().0).to_owned());
        }
        parts.join(" · ")
    }
}

/// A language's state: installed once every file its run reads is.
pub fn language_state(code: &str, state: &dyn Fn(&'static str) -> State) -> State {
    super::models::combine(registry::with_sublanguages([code]).into_iter().map(state))
}

pub fn early_print_state(code: &str, state: &dyn Fn(&'static str) -> State) -> Option<State> {
    let models = registry::early_print_models(code);
    (!models.is_empty()).then(|| super::models::combine(models.iter().map(|m| state(m))))
}

pub fn name(code: &str, strings: &Strings) -> String {
    registry::language(code)
        .map_or_else(|| code.to_owned(), |l| strings.text(l.name_key).to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Selected,
    Installed,
    Missing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    Ready,
    Missing,
    Downloading,
    Error,
}

impl Display {
    pub fn key(self) -> &'static str {
        match self {
            Self::Ready => "ocr.languageModelState.ready",
            Self::Missing => "ocr.languageModelState.missing",
            Self::Downloading => "ocr.languageModelState.downloading",
            Self::Error => "ocr.languageModelState.error",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub code: &'static str,
    pub label: String,
    pub group: Group,
    pub primary: bool,
    /// At the limit only removal is possible; the last choice is required.
    pub disabled: bool,
    /// The only selected language cannot be removed.
    pub last: bool,
    pub display: Display,
}

/// Ordered selection summary followed by the complete installed list, then
/// the rest, each sorted by name in the interface language; a search keeps the selected ones and
/// matches the code, its two-letter form, the name and the English name.
/// D28: ICU's alias table is not reproduced, so a query such as `ger` matches only what contains it.
pub fn items(
    settings: &Settings,
    state: &dyn Fn(&'static str) -> State,
    failed: &[&str],
    query: &str,
    strings: &Strings,
) -> Vec<Item> {
    let query = query.trim().to_lowercase();
    let regional = registry::of_interface(&query);
    let order = NAME_ORDER[strings.language];
    let at_limit = settings.languages.len() >= MAX_LANGUAGES_PER_PAGE;
    let mut items: Vec<(usize, Item)> = LANGUAGES
        .iter()
        .enumerate()
        .flat_map(|(index, language)| {
            let label = strings.text(language.name_key).to_owned();
            let selected = settings.languages.iter().position(|c| *c == language.code);
            let model = language_state(language.code, state);
            let group = match model {
                State::Installed => Group::Installed,
                _ => Group::Missing,
            };
            let matches = query.is_empty()
                || regional == Some(language.code)
                || [
                    Some(language.code),
                    language.short,
                    Some(&label),
                    Some(language.english),
                ]
                .into_iter()
                .flatten()
                .any(|candidate| candidate.to_lowercase().contains(&query));
            if selected.is_none() && !matches {
                return [None, None];
            }
            let item = Item {
                code: language.code,
                label,
                group,
                primary: selected == Some(0),
                disabled: if selected.is_some() {
                    settings.languages.len() == 1
                } else {
                    at_limit
                },
                last: selected.is_some() && settings.languages.len() <= 1,
                display: if registry::with_sublanguages([language.code])
                    .iter()
                    .any(|code| failed.contains(code))
                {
                    Display::Error
                } else {
                    match model {
                        State::Installed => Display::Ready,
                        State::Downloading => Display::Downloading,
                        State::Missing => Display::Missing,
                        State::Unreadable => Display::Error,
                    }
                },
            };
            [
                selected.map(|rank| {
                    (
                        rank,
                        Item {
                            group: Group::Selected,
                            ..item.clone()
                        },
                    )
                }),
                matches.then_some((usize::from(order[index]), item)),
            ]
        })
        .flatten()
        .collect();
    items.sort_by_key(|(rank, item)| (item.group, *rank));
    items.into_iter().map(|(_, item)| item).collect()
}

#[test]
fn samples_stay_in_disjoint_ranges() {
    assert_eq!(
        custom_pages("5-6,20-23", 25).unwrap().sample(),
        Some([6, 22])
    );
    assert_eq!(custom_pages("18", 25).unwrap().sample(), None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::catalog;

    fn installed(code: &'static str) -> State {
        if matches!(code, "eng" | "rus") {
            State::Installed
        } else {
            State::Missing
        }
    }

    #[test]
    fn the_download_size_counts_only_files_that_are_not_here() {
        let settings = Settings {
            languages: vec!["rus"],
            ..Settings::default()
        };
        assert_eq!(settings.download_bytes(&|_| State::Installed), 0);
        let bytes = settings.download_bytes(&|code| {
            if code == "rus" {
                State::Missing
            } else {
                State::Installed
            }
        });
        assert_eq!(bytes, registry::model("rus").unwrap().bytes);
        assert!(settings.download_bytes(&|_| State::Missing) >= bytes);
    }

    #[test]
    fn one_to_four_languages_with_primary_promotion_and_removal() {
        let mut settings = Settings::default();
        settings.toggle("eng");
        assert_eq!(settings.languages, ["eng"], "the last language stays");
        for code in ["rus", "syr", "heb", "ara"] {
            settings.toggle(code);
        }
        assert_eq!(
            settings.languages,
            ["eng", "rus", "syr", "heb"],
            "at most four"
        );
        settings.promote("syr");
        assert_eq!(settings.languages, ["syr", "eng", "rus", "heb"]);
        settings.toggle("syr");
        assert_eq!(settings.languages, ["eng", "rus", "heb"]);
        let strings = Strings::new(catalog::language("en"));
        assert_eq!(settings.summary(&strings), "English + 2");
        settings.toggle("heb");
        assert_eq!(settings.summary(&strings), "English, Russian");
    }

    #[test]
    fn items_group_sort_and_search_as_the_picker_does() {
        let strings = Strings::new(catalog::language("en"));
        let mut settings = Settings::default();
        settings.toggle("syr");
        let all = items(&settings, &installed, &[], "", &strings);
        let codes: Vec<_> = all.iter().map(|item| item.code).collect();
        assert_eq!(
            &codes[..4],
            ["eng", "syr", "eng", "rus"],
            "selected in order, then installed"
        );
        assert!(all[0].primary && !all[1].primary);
        assert_eq!(all[4].label, "Albanian", "the rest sorted by name");
        assert_eq!(all.len(), LANGUAGES.len() + settings.languages.len());
        // The two-letter code, the English name and the selected languages stay.
        let found: Vec<_> = items(&settings, &installed, &[], " FR ", &strings)
            .into_iter()
            .map(|item| item.code)
            .collect();
        assert_eq!(found, ["eng", "syr", "fra"]);
        for (tag, code) in [("pt-BR", "por"), ("fr-CA", "fra"), ("he-IL", "heb")] {
            let found: Vec<_> = items(&settings, &installed, &[], tag, &strings)
                .into_iter()
                .filter(|item| item.group != Group::Selected)
                .map(|item| item.code)
                .collect();
            assert_eq!(found, [code]);
        }
        let none = items(&settings, &installed, &[], "zzz", &strings);
        assert_eq!(none.len(), 2);
        // A localized name with diacritics, in its interface language.
        let fr = Strings::new(catalog::language("fr"));
        let found: Vec<_> = items(&settings, &installed, &[], "tchèque", &fr)
            .into_iter()
            .filter(|item| item.group != Group::Selected)
            .map(|item| item.code)
            .collect();
        assert_eq!(found, ["ces"]);
        let ru = Strings::new(catalog::language("ru"));
        let found: Vec<_> = items(&settings, &installed, &[], "немец", &ru)
            .into_iter()
            .filter(|item| item.group != Group::Selected)
            .map(|item| item.code)
            .collect();
        assert_eq!(found, ["deu"]);
    }

    #[test]
    fn the_limit_disables_others_and_failures_show() {
        let strings = Strings::new(catalog::language("en"));
        let mut settings = Settings::default();
        for code in ["rus", "deu", "fra"] {
            settings.toggle(code);
        }
        let all = items(&settings, &installed, &["deu"], "", &strings);
        assert!(
            all.iter()
                .filter(|i| i.group != Group::Selected)
                .all(|i| i.disabled != settings.languages.contains(&i.code))
        );
        let deu = all.iter().find(|i| i.code == "deu").unwrap();
        assert_eq!(deu.display, Display::Error);
    }

    #[test]
    fn download_count_includes_early_print_for_latin_only_runs() {
        let mut settings = Settings::default();
        assert_eq!(
            settings.download_count(&installed),
            1,
            "English needs ita_old and fra"
        );
        let everything = |_: &'static str| State::Installed;
        assert_eq!(settings.download_count(&everything), 0);
        settings.toggle("rus");
        assert_eq!(
            settings.download_count(&installed),
            0,
            "a mixed-script run reads no early print"
        );
        settings.toggle("ell");
        assert_eq!(
            settings.download_count(&installed),
            1,
            "Greek and its grc sub-language"
        );
    }

    #[test]
    fn custom_pages_are_a_list_of_ascending_spans_within_the_document() {
        let mut settings = Settings::default();
        assert_eq!(settings.pages(3, 10), Some(Pages::All { count: 10 }));
        settings.page_range = PageRange::Current;
        assert_eq!(settings.pages(3, 10), Some(Pages::Ranges(vec![(3, 3)])));
        settings.page_range = PageRange::Custom;
        settings.custom = "8, 1-3, 2–5, 4..5, 9 — 10".into();
        assert_eq!(
            settings.pages(1, 10),
            Some(Pages::Ranges(vec![(1, 5), (8, 10)]))
        );
        for refused in ["8, 1-3, 12", "5-2", " , ", "1,", "x", "9-20"] {
            assert_eq!(custom_pages(refused, 10), None, "{refused}");
        }
        settings.custom = "11".into();
        assert_eq!(settings.pages(1, 10), None);
    }

    #[test]
    fn poor_scan_brings_cleanup_and_takes_it_back() {
        let mut settings = Settings::default();
        settings.set_quality(Quality::PoorScan);
        assert_eq!(settings.preprocessing, Preprocessing::Clean);
        settings.set_quality(Quality::Accurate);
        assert_eq!(settings.preprocessing, Preprocessing::Off);
        settings.preprocessing = Preprocessing::Clean;
        settings.segmentation = Segmentation::SparseText;
        let strings = Strings::new(catalog::language("en"));
        assert_eq!(
            settings.options_summary(&strings),
            "Use dictionaries · Clean scan · Sparse text"
        );
        settings.reset_options();
        assert_eq!(settings, Settings::default());
    }

    #[test]
    fn ocr_p10_greek_shows_a_failed_required_model_but_unrelated_rows_do_not() {
        let strings = Strings::new(catalog::language("en"));
        let mut settings = Settings::default();
        settings.toggle("ell");
        let state = |code: &'static str| {
            if code == "grc" {
                State::Missing
            } else {
                State::Installed
            }
        };
        let rows = items(&settings, &state, &["grc"], "", &strings);
        let display = |code| rows.iter().find(|row| row.code == code).unwrap().display;
        assert_eq!(display("eng"), Display::Ready);
        assert_eq!(display("grc"), Display::Error);
        assert_eq!(display("ell"), Display::Error);
    }
}
