//! Read-only language checks. Only the separate scan job receives an installed model.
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

pub(crate) fn inspect(host: &impl Host) -> Result<LanguageEvidence> {
    let mut pdf = OcrPdfSession::open(host)?;
    let n = pdf.page_count();
    if n == 0 {
        return Ok(LanguageEvidence::Empty);
    }
    let mut numbers = vec![1 + (n - 1) / 3, n - (n - 1) / 3];
    numbers.dedup();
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
    page.lines()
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

/// The same two interior leaves as text inspection. Stop before a second
/// recognition on slow hosts, sparse pages, or a change of power source.
pub(crate) fn scan(host: &impl Host) -> Result<LanguageEvidence> {
    let mut pdf = OcrPdfSession::open(host)?;
    let n = pdf.page_count();
    if n < 4 || !on_mains() {
        return Ok(LanguageEvidence::Empty);
    }
    let pages = [1 + (n - 1) / 3, n - (n - 1) / 3];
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
    let start = std::time::Instant::now();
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
        if !texts.is_empty() && (start.elapsed().as_secs_f64() > 5. || !on_mains()) {
            return Ok(LanguageEvidence::Empty);
        }
        let dpi = pdf.bounded_page_dpi(page, 200.)?.unwrap_or(200.).min(200.);
        let (w, h, pixels) = pdf.prepare_page_raster(page, dpi)?.into_rgb()?;
        let (pixels, _) = evb_scan_cleanup::ocr::classify_ocr_paper(w, h, pixels)?;
        let mut raster = super::raster::OcrRaster::from_rgb(w, h, pixels);
        raster.compact_grayscale();
        let lines = pool.run(|threads| {
            reader.recognize_borrowed_with_threads(raster.as_ocr_image(), threads)
        })?;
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
        if text.split_whitespace().count() < 50 {
            return Ok(LanguageEvidence::Uncertain);
        }
        texts.push(text);
    }
    Ok(
        agreement(&texts[0], &texts[1], true).map_or(LanguageEvidence::Uncertain, |code| {
            LanguageEvidence::Scan(code.into())
        }),
    )
}

#[cfg(target_os = "macos")]
fn on_mains() -> bool {
    std::process::Command::new("/usr/bin/pmset")
        .args(["-g", "batt"])
        .output()
        .is_ok_and(|p| {
            p.status.success()
                && String::from_utf8_lossy(&p.stdout)
                    .lines()
                    .next()
                    .is_some_and(|s| s.contains("'AC Power'"))
        })
}

#[cfg(target_os = "linux")]
fn on_mains() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else {
        return false;
    };
    let mut battery = false;
    for e in entries.flatten() {
        let read = |name: &str| std::fs::read_to_string(e.path().join(name)).unwrap_or_default();
        if read("type").trim() == "Battery" {
            battery = true
        } else if read("online").trim() == "1" {
            return true;
        }
    }
    !battery
}

#[cfg(target_os = "windows")]
fn on_mains() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: the output pointer is valid for the duration of the call.
    unsafe { GetSystemPowerStatus(&mut status) != 0 && status.ACLineStatus == 1 }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn on_mains() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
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
