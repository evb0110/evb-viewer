//! Every language, label key, icon name and reader command comes from the
//! shared TypeScript registry. Only inflate the current language.
use flate2::read::GzDecoder;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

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

impl Default for Strings {
    fn default() -> Self {
        Self::new(language(DEFAULT))
    }
}

impl Strings {
    pub fn new(language: usize) -> Self {
        let reader = GzDecoder::new(CATALOGS[language]);
        let entries = serde_json::from_reader(reader).expect("embedded desktop translations");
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
            ("fr" | "pt" | "pt-BR", 0) | (_, 1) => "one",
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
            .replace("{count}", &count.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
