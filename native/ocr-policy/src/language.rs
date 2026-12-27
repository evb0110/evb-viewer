//! Relative language evidence within a known script. Neither confidence nor
//! the Greek spelling override is a probability or a suggestion decision.
use crate::{letter, mark, Script};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Match {
    pub code: &'static str,
    pub confidence: f64,
    pub margin: f64,
    pub likelihood: f64,
    pub early_print: bool,
    pub plausible: bool,
}

type Counts = HashMap<&'static str, f64>;
struct Profile {
    code: &'static str,
    grams: Counts,
    words: Counts,
    marks: Counts,
    letters: f64,
}

fn unpack(data: &'static str) -> Counts {
    data.split_whitespace()
        .map(|token| {
            let (key, weight) = token.split_at(token.len() - 1);
            (
                key,
                (f64::from(weight.as_bytes()[0] - b'A') / 4.).exp().round(),
            )
        })
        .collect()
}

// Generator order breaks ties, just as in the TypeScript pilot.
static PROFILES: LazyLock<HashMap<Script, Vec<Profile>>> = LazyLock::new(|| {
    let mut groups = HashMap::<_, Vec<_>>::new();
    for line in include_str!("profiles.tsv").lines() {
        let mut fields = line.split('\t');
        let grams = unpack(fields.next().unwrap());
        let words = unpack(fields.next().unwrap());
        let marks = unpack(fields.next().unwrap());
        let code = fields.next().unwrap();
        let letters = grams
            .iter()
            .filter(|(k, _)| k.encode_utf16().count() == 1)
            .map(|(_, v)| v)
            .sum();
        groups
            .entry(Script::language(code).unwrap())
            .or_default()
            .push(Profile {
                code,
                grams,
                words,
                marks,
                letters,
            });
    }
    groups
});

fn fold(text: &str) -> String {
    let mut out = String::new();
    for c in text.nfd().filter(|&c| !mark(c)) {
        let replacement = match c {
            'ß' => "ss",
            'ł' => "l",
            'ø' => "o",
            'æ' => "ae",
            'œ' => "oe",
            'đ' | 'ð' => "d",
            'ı' => "i",
            'þ' => "th",
            'ſ' => "s",
            _ => {
                out.push(c);
                continue;
            }
        };
        out.push_str(replacement);
    }
    out
}

fn long_s(words: &[String]) -> bool {
    let (mut f, mut s) = (0, 0);
    for word in words {
        for (a, b) in word.chars().zip(word.chars().skip(1)) {
            if letter(b) {
                f += usize::from(a == 'f');
                s += usize::from(a == 's');
            }
        }
    }
    f + s >= 30 && f * 100 >= 45 * (f + s)
}

impl Profile {
    fn measure(&self, words: &[String], marks: &[char]) -> f64 {
        let count = |key: &str| self.grams.get(key).copied().unwrap_or_default();
        let mut score = 0.;
        let mut letters = 0;
        for word in words {
            // Byte offsets into a rolling three-character window.
            let bounded = format!("_{word}_");
            let (mut start, mut left) = (0, 0);
            for (i, c) in bounded.char_indices().skip(1) {
                let end = i + c.len_utf8();
                let uni = (count(&bounded[i..end]) + 0.5) / (self.letters + 20.);
                let bi = (count(&bounded[left..end]) + 6. * uni) / (count(&bounded[left..i]) + 6.);
                let chance = if left == 0 {
                    0.22 * uni + 0.78 * bi
                } else {
                    let tri =
                        (count(&bounded[start..end]) + 5. * bi) / (count(&bounded[start..i]) + 5.);
                    0.13 * uni + 0.28 * bi + 0.59 * tri
                };
                score += chance.min(1.).ln();
                letters += 1;
                (start, left) = (left, i);
            }
            if let Some(n) = self.words.get(word.as_str()) {
                score += (0.8 + n.ln_1p()).min(3.);
            }
        }
        for c in marks {
            if let Some(n) = self.marks.get(c.encode_utf8(&mut [0; 4]) as &str) {
                score += n.ln_1p().min(3.);
            }
        }
        score / f64::from(letters.max(1))
    }
}

pub fn identify(text: &str, script: Script, preserve_marks: bool) -> Match {
    let lower = text.nfc().collect::<String>().to_lowercase();
    let raw: Vec<_> = lower
        .split(|c| !letter(c) && !mark(c))
        .map(|w| w.trim_start_matches(mark))
        .filter(|w| !w.is_empty())
        .collect();
    let words: Vec<_> = raw.iter().map(|w| fold(w)).collect();
    let early_print = script == Script::Latin && (text.contains('ſ') || long_s(&words));
    let restored = early_print.then(|| {
        words
            .iter()
            .map(|w| {
                let mut chars = w.chars().peekable();
                let mut result = String::new();
                while let Some(c) = chars.next() {
                    result.push(
                        if c == 'f' && chars.peek().is_some_and(|&next| letter(next)) {
                            's'
                        } else {
                            c
                        },
                    );
                }
                result
            })
            .collect::<Vec<_>>()
    });
    let mut marks = Vec::new();
    if preserve_marks {
        for c in raw.iter().flat_map(|w| w.chars()).filter(|c| !c.is_ascii()) {
            let original = c.to_string();
            if fold(&original) != original {
                marks.push(c);
            }
        }
    }
    let mut scores: Vec<_> = PROFILES[&script]
        .iter()
        .map(|profile| {
            let native = profile.measure(&words, &marks);
            let score = restored
                .as_ref()
                .map_or(native, |r| native.max(profile.measure(r, &marks)));
            (profile.code, score)
        })
        .collect();
    scores.sort_by(|a, b| b.1.total_cmp(&a.1));
    let (mut code, likelihood) = scores[0];
    let margin = scores.get(1).map_or(1., |second| likelihood - second.1);
    let letters: usize = words.iter().map(|word| word.encode_utf16().count()).sum();
    let scale = (letters as f64 * 0.36).min(80.);
    let mut confidence = 1.
        / scores
            .iter()
            .map(|(_, s)| ((s - likelihood) * scale).exp())
            .sum::<f64>();
    let plausible = likelihood >= -3.42
        && words
            .iter()
            .flat_map(|w| w.chars())
            .collect::<HashSet<_>>()
            .len()
            >= 5;
    if script == Script::Greek && !marks.is_empty() {
        let polytonic = raw
            .iter()
            .filter(|w| w.chars().any(|c| ('\u{1f00}'..='\u{1fff}').contains(&c)))
            .count();
        code = if polytonic * 5 >= raw.len() {
            "grc"
        } else {
            "ell"
        };
        confidence = 1.;
    }
    Match {
        code,
        confidence,
        margin,
        likelihood,
        early_print,
        plausible,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ties_are_stable_but_empty_text_is_not_evidence() {
        let result = identify("123 !", Script::Latin, true);
        assert_eq!(result.code, "eng");
        assert_eq!(result.margin, 0.);
        assert!(!result.plausible);
    }

    #[test]
    fn matches_pilot_on_normalized_accents_and_early_print() {
        let french = "la forêt où nous étions avant le lever du soleil";
        for text in [french.to_owned(), french.nfd().collect()] {
            let result = identify(&text, Script::Latin, true);
            assert_eq!(result.code, "fra");
            assert!((result.margin - 0.8802206698679469).abs() < 1e-10);
            assert!((result.likelihood + 1.8073043210998394).abs() < 1e-10);
        }
        let german = "die menfchen find frei und gleich an würde und rechten geboren ".repeat(12);
        let result = identify(&german, Script::Latin, true);
        assert!(result.early_print && result.plausible);
        assert_eq!(result.code, "deu");
        assert!((result.likelihood + 1.4767846796983843).abs() < 1e-10);
        assert!(identify("ſ", Script::Latin, true).early_print);
    }
}
