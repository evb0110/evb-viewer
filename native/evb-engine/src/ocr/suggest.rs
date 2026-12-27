//! Read-only checks on two selected pages. Only the scan job receives a model.
use super::{Host, OcrPdfSession, Result};
use evb_ocr_policy::{language::identify, Script};
use std::collections::HashSet;

#[derive(serde::Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum LanguageEvidence {
    Empty,
    Uncertain,
    Suggested(String),
    Scan(String),
}

pub(crate) fn inspect(host: &impl Host, numbers: [u32; 2]) -> Result<LanguageEvidence> {
    let mut pdf = OcrPdfSession::open(host)?;
    let n = pdf.page_count();
    if numbers[0] == 0 || numbers[0] >= numbers[1] || numbers[1] > n {
        return Ok(LanguageEvidence::Empty);
    }
    let visible: Vec<_> = pdf
        .inspect_text_visibility(&numbers)?
        .into_iter()
        .filter(|p| {
            p.painted_text
                && !p.hidden_text
                && !p.evb_ocr_layer
                && p.uncertain.is_none()
                && p.unsupported.is_none()
                && p.image_coverage < 0.5
        })
        .map(|p| p.page_number)
        .collect();
    if visible.is_empty() {
        return Ok(LanguageEvidence::Empty);
    }
    let texts = pdf.probe_page_texts(&visible)?;
    let pages: Vec<_> = texts
        .values()
        .filter(|t| t.unreadable.is_none() && !t.text.trim().is_empty())
        .map(|t| t.text.as_str())
        .collect();
    Ok(match pages.as_slice() {
        [] => LanguageEvidence::Empty,
        [a, b] => agree(a, b).map_or(LanguageEvidence::Uncertain, |code| {
            LanguageEvidence::Suggested(code.into())
        }),
        _ => LanguageEvidence::Uncertain,
    })
}

fn body(page: &str) -> Vec<String> {
    use unicode_normalization::UnicodeNormalization;
    page.nfc()
        .collect::<String>()
        .lines()
        .map(|line| {
            line.split(|c: char| !c.is_alphabetic())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        })
        .filter(|l| !l.is_empty())
        .collect()
}

fn agree(a: &str, b: &str) -> Option<&'static str> {
    agreement(a, b, false)
}

fn agreement(a: &str, b: &str, scan: bool) -> Option<&'static str> {
    let (a, b) = (body(a), body(b));
    // Drop repeated running lines, including folios that differ only by number.
    let left: HashSet<_> = a.iter().collect();
    let shared: HashSet<_> = b.iter().filter(|line| left.contains(line)).collect();
    let clean = |lines: &[String]| {
        lines
            .iter()
            .filter(|line| !shared.contains(line))
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let pages = [clean(&a), clean(&b)];
    if pages[0] == pages[1] {
        return None;
    }
    let mut count = 0;
    let mut winner = None;
    let mut script = None;
    for text in &pages {
        let words: Vec<_> = text.split_whitespace().collect();
        if words.len() < 50 || words.iter().collect::<HashSet<_>>().len() < 25 {
            return None;
        }
        count += words.len();
        for c in text.chars().filter(|c| c.is_alphabetic()) {
            let current = Script::of(c)?;
            if !matches!(current, Script::Latin | Script::Cyrillic)
                || *script.get_or_insert(current) != current
            {
                return None;
            }
        }
        if scan && script? != Script::Latin {
            return None;
        }
        let reading = identify(text, script?, !scan);
        if (scan && reading.early_print)
            || !reading.plausible
            || reading.likelihood < -2.65
            || reading.margin < 0.08
            || *winner.get_or_insert(reading.code) != reading.code
        {
            return None;
        }
    }
    if count < 150 {
        return None;
    }
    let pooled = identify(&pages.join(" "), script?, !scan);
    winner.filter(|&code| {
        (!scan || !pooled.early_print)
            && code == pooled.code
            && pooled.plausible
            && pooled.likelihood >= -2.50
            && pooled.margin >= 0.12
    })
}

/// Only the two selected interior pages. The desktop limits the whole process.
pub(crate) fn scan(host: &impl Host, pages: [u32; 2]) -> Result<LanguageEvidence> {
    let mut pdf = OcrPdfSession::open(host)?;
    let n = pdf.page_count();
    if pages[0] <= 1 || pages[0] >= pages[1] || pages[1] >= n {
        return Ok(LanguageEvidence::Empty);
    }
    let visibility = pdf.inspect_text_visibility(&pages)?;
    if visibility.len() != 2
        || visibility.iter().any(|p| {
            p.image_coverage < 0.5
                || p.painted_text
                || p.hidden_text
                || p.evb_ocr_layer
                || p.uncertain.is_some()
                || p.unsupported.is_some()
        })
    {
        return Ok(LanguageEvidence::Empty);
    }
    let model = evb_ocr::Model::from_bytes("eng", &host.input(1)?)?;
    let pool = super::PageThreads::new(1)?;
    let reader = evb_ocr::Recognizer::new(
        vec![model],
        evb_ocr::Options {
            dpi: 200,
            ..Default::default()
        },
    )?;
    let mut texts = Vec::new();
    for page in pages {
        let dpi = pdf.bounded_page_dpi(page, 200.)?.unwrap_or(200.).min(200.);
        let (w, h, pixels) = pdf.prepare_page_raster(page, dpi)?.into_rgb()?;
        let (pixels, _) = evb_scan_cleanup::ocr::classify_ocr_paper(w, h, pixels)?;
        let mut raster = super::raster::OcrRaster::from_rgb(w, h, pixels);
        raster.compact_grayscale();
        let lines = pool.run(|threads| {
            reader.recognize_borrowed_with_threads(raster.as_ocr_image(), threads)
        })?;
        // Require a majority of sure words on each page before trusting their script.
        let words = lines.iter().flat_map(|l| &l.words);
        let count = words.clone().count();
        if count < 50 || words.filter(|w| w.confidence >= 75).count() * 2 <= count {
            return Ok(LanguageEvidence::Uncertain);
        }
        let text = lines
            .into_iter()
            .map(|line| {
                line.words
                    .into_iter()
                    .map(|word| word.text)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect::<Vec<_>>()
            .join("\n");
        texts.push(text);
    }
    Ok(
        agreement(&texts[0], &texts[1], true).map_or(LanguageEvidence::Uncertain, |code| {
            LanguageEvidence::Scan(code.into())
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn body_is_canonically_equivalent() {
        assert_eq!(
            body("Français très й"),
            body("Franc\u{327}ais tre\u{300}s и\u{306}")
        );
    }
    #[test]
    fn independent_body_pages_must_agree() {
        let a="Jeder Mensch hat das Recht auf eine Ausbildung und auf freie Wahl der Arbeit. Die Kinder gehen in die Schule und die Eltern arbeiten in der Stadt. Am Abend lesen alle gemeinsam ein neues Buch. ";
        let b="Alle Menschen sind frei und gleich an Würde und Rechten geboren. Sie sollen einander im Geist der Brüderlichkeit begegnen und haben die gleichen Rechte vor dem Gesetz. Das gilt für jeden von uns ohne Unterschied. ";
        let first = format!("Buch 15\n{}", a.repeat(3));
        let second = format!("Buch 31\n{}", b.repeat(3));
        assert_eq!(agree(&first, &second), Some("deu"));
        assert_eq!(agreement(&first, &second, true), Some("deu"));
        assert_eq!(
            agreement(&first.replace("ist", "iſt"), &format!("ſ {second}"), true),
            None
        );
        assert_eq!(agree(&first, &first.replace("15", "20")), None);
        assert_eq!(agree(a, b), None);
        assert_eq!(agree(&first,&"Everyone has the right to work and to education. Every child has a right to live in a home with food and shelter and the support of their family. ".repeat(3)),None);
        assert_eq!(
            agree(&format!("{first}\nOne"), &format!("{first}\nTwo")),
            None
        );
    }
}
