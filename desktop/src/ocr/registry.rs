//! The OCR language and model registry, generated at build time from
//! `packages/contracts/ocrLanguages.ts` (the one table every client reads)
//! and the picker's name keys. A translated name never serves as a key.

pub struct Language {
    pub code: &'static str,
    /// The writing system: `latin`, `cyrillic`, `greek`, `georgian`, `hebrew`, `arabic` or `syriac`.
    pub script: &'static str,
    pub rtl: bool,
    pub name_key: &'static str,
    /// The canonical English name, which search also matches in other interface languages.
    pub english: &'static str,
    /// The two-letter code ICU canonicalizes this code to, when there is one.
    pub short: Option<&'static str>,
}

/// One pinned model file in evb-ocr-models.
pub struct Model {
    pub code: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub bytes: u64,
    pub name_key: &'static str,
}

include!(concat!(env!("OUT_DIR"), "/ocr_registry.rs"));

pub fn language(code: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|language| language.code == code)
}

pub fn model(code: &str) -> Option<&'static Model> {
    MODELS.iter().find(|model| model.code == code)
}

/// The registry's own codes for `codes`: known ones, once each, as many as one page may use.
pub fn known<'a>(codes: impl IntoIterator<Item = &'a str>) -> Vec<&'static str> {
    let mut out = Vec::new();
    for language in codes.into_iter().filter_map(language) {
        if !out.contains(&language.code) && out.len() < MAX_LANGUAGES_PER_PAGE {
            out.push(language.code);
        }
    }
    out
}

/// The recognition language of an interface language such as `de` or `pt-BR`.
pub fn of_interface(locale: &str) -> Option<&'static str> {
    let base = locale.split('-').next().unwrap_or(locale);
    LANGUAGES
        .iter()
        .find(|language| language.short == Some(base))
        .map(|language| language.code)
}

pub fn is_latin(code: &str) -> bool {
    language(code).is_some_and(|language| language.script == "latin")
}

/// `getEarlyPrintModelCodes`: the early-print models a Latin-script language reads beside its own.
pub fn early_print_models(code: &str) -> &'static [&'static str] {
    match code {
        _ if !is_latin(code) => &[],
        "lat" => &EARLY_PRINT[..3],
        _ => &EARLY_PRINT[..2],
    }
}

/// `withOcrModelSublanguages`: each model and the sub-languages its config loads, once each, in order.
pub fn with_sublanguages<'a>(codes: impl IntoIterator<Item = &'a str>) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for code in codes {
        let Some(model) = model(code) else {
            continue;
        };
        let subs = SUBLANGUAGES
            .iter()
            .find(|(owner, _)| *owner == model.code)
            .map_or(&[][..], |(_, subs)| *subs);
        for code in std::iter::once(model.code).chain(subs.iter().copied()) {
            if !out.contains(&code) {
                out.push(code);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_matches_the_typescript_contract() {
        assert_eq!(LANGUAGES.len(), 36);
        assert_eq!(MODELS.len(), 38);
        assert_eq!(MAX_LANGUAGES_PER_PAGE, 4);
        let eng = model("eng").unwrap();
        assert_eq!(
            eng.sha256,
            "57379f36691b9e26be57bdf14b2e5543636f96d78ce7c361d4075135e6425e01"
        );
        assert_eq!(eng.bytes, 9_556_501);
        assert!(eng.url.starts_with(
            "https://raw.githubusercontent.com/evb0110/evb-ocr-models/2fa989c591b7ea28b54d956878ab3a995a319912/"
        ));
        assert!(
            model("lat_dictionary")
                .unwrap()
                .url
                .ends_with("/lat.traineddata")
        );
        for model in MODELS {
            assert_eq!(model.sha256.len(), 64, "{}", model.code);
        }
        for order in NAME_ORDER {
            let mut sorted = order.to_vec();
            sorted.sort_unstable();
            assert_eq!(sorted, (0..LANGUAGES.len() as u16).collect::<Vec<_>>());
        }
        assert_eq!(NAME_ORDER.len(), crate::shell::catalog::LANGUAGES.len());
    }

    #[test]
    fn every_interface_language_has_a_recognition_language() {
        let codes = crate::shell::catalog::LANGUAGES
            .iter()
            .map(|(locale, _)| (*locale, of_interface(locale)));
        for (locale, code) in codes {
            let expected = match locale {
                "en" => "eng",
                "ru" => "rus",
                "fr" => "fra",
                "de" => "deu",
                "es" => "spa",
                "it" => "ita",
                "pt" | "pt-BR" => "por",
                "nl" => "nld",
                other => panic!("which language does OCR read for {other}?"),
            };
            assert_eq!(code, Some(expected), "{locale}");
        }
    }

    #[test]
    fn sublanguages_and_early_print_models_follow_the_contract() {
        assert_eq!(
            with_sublanguages(["ell", "eng", "ell"]),
            ["ell", "grc", "eng"]
        );
        // `~srp_latn` keeps that recognizer out: Serbian reads only its own model.
        assert_eq!(with_sublanguages(["srp"]), ["srp"]);
        assert_eq!(
            early_print_models("lat"),
            ["ita_old", "fra", "lat_dictionary"]
        );
        assert_eq!(early_print_models("eng"), ["ita_old", "fra"]);
        assert!(early_print_models("rus").is_empty());
    }
}
