//! Every language, label key, icon name and reader command comes from the
//! shared TypeScript registry. Only inflate the current language.
use flate2::read::GzDecoder;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Copy)]
struct NumberFormat {
    decimal: &'static str,
    group: &'static str,
    min_group_digits: usize,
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

    /// The locale's decimal separator (`"."` for English, `","` for the other eight languages).
    #[allow(dead_code)]
    pub fn decimal_separator(&self) -> &'static str {
        NUMBER_FORMATS
            .get(self.language)
            .map_or(".", |fmt| fmt.decimal)
    }

    /// Formats a byte count using Stable's `formatBytes` rules
    /// (`app/utils/formatters.ts`): localized units (`common.unit*`), localized
    /// decimal separator, and `Intl.NumberFormat`-matching thousands grouping.
    pub fn format_bytes(&self, bytes: u64) -> String {
        const UNITS: [&str; 4] = [
            "common.unitKilobyte",
            "common.unitMegabyte",
            "common.unitGigabyte",
            "common.unitTerabyte",
        ];
        let fmt = NUMBER_FORMATS
            .get(self.language)
            .copied()
            .unwrap_or(NumberFormat {
                decimal: ".",
                group: ",",
                min_group_digits: 4,
            });
        if bytes < 1024 {
            let number = format_grouped_digits(&bytes.to_string(), fmt);
            return format!("{number} {}", self.text("common.unitByte"));
        }
        let mut value = bytes as f64;
        let mut unit_index = 0usize;
        loop {
            value /= 1024.0;
            if value < 1024.0 || unit_index + 1 >= UNITS.len() {
                break;
            }
            unit_index += 1;
        }
        let decimals = if value >= 10.0 { 1 } else { 2 };
        let raw = format!("{value:.decimals$}");
        let formatted = match raw.split_once('.') {
            Some((int_part, frac_part)) => format!(
                "{}{}{}",
                format_grouped_digits(int_part, fmt),
                fmt.decimal,
                frac_part
            ),
            None => format_grouped_digits(&raw, fmt),
        };
        format!("{formatted} {}", self.text(UNITS[unit_index]))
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
            let is_key = key.contains('.')
                && key.split('.').all(|part| {
                    !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                });
            is_key.then_some(key)
        })
    }

    #[test]
    fn every_literal_key_in_the_sources_is_in_the_english_catalogue() {
        let strings = Strings::new(language("en"));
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
}
