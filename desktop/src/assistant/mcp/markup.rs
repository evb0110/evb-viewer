//! The text a markup covers (`createTextMarkupFromText`): the n-th match of the asked text on a page's
//! text layer, as the PDF quads a selection of it has. Read off the UI thread from the tab's revision;
//! the markup itself is added on the UI thread, guarded by that revision.
use crate::{
    search::visual::{contains_unsegmented_script, word},
    selection::Inventory,
};
use serde_json::Value;

pub struct Found {
    pub quads: Vec<[f64; 8]>,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    /// A real character in `page.text()`, spanning `start..end` in UTF-8 bytes.
    Char { start: usize, end: usize },
    /// A collapsed whitespace run or visual gap between runs, standing for `' '`.
    Space { byte: usize },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunDir {
    Ltr,
    Rtl,
    Ttb,
}

#[derive(Clone, Copy)]
struct RunGeo {
    dir: RunDir,
    transform: Option<[f64; 6]>,
    width: Option<f64>,
    height: Option<f64>,
    space_width: Option<f64>,
}

fn is_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

/// Case-folds one character at a time so each folded unit keeps its source span,
/// and folds Greek word-final sigma `ς` to `σ` (matching `buildRangeFromPageText.ts`).
fn fold_char(c: char, case_sensitive: bool) -> String {
    if case_sensitive {
        c.to_string()
    } else {
        c.to_lowercase()
            .map(|ch| if ch == 'ς' { 'σ' } else { ch })
            .collect()
    }
}

fn extract_run_geos(data: &Value) -> Vec<RunGeo> {
    let mut out = Vec::new();
    let Some(items) = data["content"]["items"].as_array() else {
        return out;
    };
    for entry in items {
        let Some(text) = entry.get("str").and_then(Value::as_str) else {
            continue;
        };
        if text.is_empty() {
            continue;
        }
        let dir = match entry.get("dir").and_then(Value::as_str) {
            Some("rtl") => RunDir::Rtl,
            Some("ttb") => RunDir::Ttb,
            _ => RunDir::Ltr,
        };
        let transform = entry
            .get("transform")
            .and_then(Value::as_array)
            .and_then(|arr| {
                if arr.len() != 6 {
                    return None;
                }
                let mut m = [0.0f64; 6];
                for (slot, val) in m.iter_mut().zip(arr.iter()) {
                    let n = val.as_f64()?;
                    if !n.is_finite() {
                        return None;
                    }
                    *slot = n;
                }
                Some(m)
            });
        let finite = |key: &str| {
            entry
                .get(key)
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
        };
        out.push(RunGeo {
            dir,
            transform,
            width: finite("width"),
            height: finite("height"),
            space_width: finite("spaceWidth"),
        });
    }
    out
}

/// Returns true when two adjacent non-empty runs have a clear visual break (different
/// writing direction, different baseline, or a horizontal word gap) rather than being
/// contiguous parts of one word.
fn has_visual_gap(prev: RunGeo, curr: RunGeo) -> bool {
    if prev.dir != curr.dir {
        return true;
    }
    let (Some([a, b, c, d, px, py]), Some([.., cx, cy])) = (prev.transform, curr.transform) else {
        return false;
    };
    let scale = a.hypot(b);
    if !scale.is_finite() || scale <= f64::EPSILON {
        return false;
    }
    let (ux, uy, advance, em) = match prev.dir {
        RunDir::Ttb => {
            let Some(ph) = prev.height else {
                return false;
            };
            (b / scale, -a / scale, ph, scale.max(c.hypot(d)))
        }
        RunDir::Ltr | RunDir::Rtl => {
            let Some(pw) = prev.width else {
                return false;
            };
            (a / scale, b / scale, pw, c.hypot(d).max(scale))
        }
    };
    let expected_x = px + ux * advance;
    let expected_y = py + uy * advance;
    let dx = cx - expected_x;
    let dy = cy - expected_y;
    let along = dx * ux + dy * uy;
    let cross = (dx * (-uy) + dy * ux).abs();
    let gap_limit = prev
        .space_width
        .filter(|w| *w > 0.0)
        .map_or((0.2 * em).max(1.0), |w| (0.5 * w).max(0.75));
    let contiguous =
        cross <= (0.5 * em).max(1.0) && along >= -(0.5 * em).max(1.0) && along <= gap_limit;
    !contiguous
}

fn normalize_needle(query: &str, case_sensitive: bool) -> String {
    let mut needle = String::new();
    let mut pending_space = false;
    for ch in query.chars() {
        if is_space(ch) {
            if !needle.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                needle.push(' ');
                pending_space = false;
            }
            needle.push_str(&fold_char(ch, case_sensitive));
        }
    }
    needle
}

/// The `occurrence`-th (one-based) match of `query` in the engine's text-layer reply `data`.
pub fn find(
    data: Value,
    query: &str,
    occurrence: usize,
    case_sensitive: bool,
    whole_word: bool,
) -> Result<Option<Found>, String> {
    let needle = normalize_needle(query, case_sensitive);
    if needle.is_empty() {
        return Ok(None);
    }
    let whole_word = whole_word && !contains_unsegmented_script(&needle);
    let geos = extract_run_geos(&data);
    let page = Inventory::from_data(data)?;
    let text = page.text();

    let mut haystack = String::new();
    let mut positions: Vec<Source> = Vec::new();
    let append = |haystack: &mut String, positions: &mut Vec<Source>, value: &str, src: Source| {
        haystack.push_str(value);
        positions.extend(std::iter::repeat_n(src, value.len()));
    };
    let separate = |haystack: &mut String, positions: &mut Vec<Source>, byte: usize| {
        if !haystack.is_empty() && !haystack.ends_with(' ') {
            append(haystack, positions, " ", Source::Space { byte });
        }
    };

    let mut prev_end: Option<usize> = None;
    let mut prev_geo: Option<RunGeo> = None;
    for (run_idx, (_, range)) in page.items().enumerate() {
        let geo = geos.get(run_idx).copied();
        if let Some(end) = prev_end {
            if end < range.start {
                // `Inventory::from_data` placed `\n` from `hasEOL` between these runs.
                separate(&mut haystack, &mut positions, end);
            } else if let (Some(pg), Some(cg)) = (prev_geo, geo)
                && has_visual_gap(pg, cg)
            {
                separate(&mut haystack, &mut positions, range.start);
            }
        }
        for (rel, ch) in text[range.clone()].char_indices() {
            let byte_start = range.start + rel;
            let byte_end = byte_start + ch.len_utf8();
            if is_space(ch) {
                separate(&mut haystack, &mut positions, byte_start);
            } else {
                let folded = fold_char(ch, case_sensitive);
                append(
                    &mut haystack,
                    &mut positions,
                    &folded,
                    Source::Char {
                        start: byte_start,
                        end: byte_end,
                    },
                );
            }
        }
        prev_end = Some(range.end);
        prev_geo = geo;
    }
    while haystack.ends_with(' ') {
        haystack.pop();
        positions.pop();
    }

    let target_occurrence = occurrence.max(1);
    let mut cursor = 0usize;
    let mut seen = 0usize;
    while cursor <= haystack.len() {
        let Some(rel) = haystack[cursor..].find(&needle) else {
            return Ok(None);
        };
        let start = cursor + rel;
        let end = start + needle.len();
        // Never match half of a multi-unit folded source character (e.g. "i" inside "İ").
        let splits_source = (start > 0 && positions[start - 1] == positions[start])
            || (end < haystack.len() && positions[end - 1] == positions[end]);
        let before = haystack[..start].chars().next_back();
        let after = haystack[end..].chars().next();
        let boundary_ok = !whole_word || (!before.is_some_and(word) && !after.is_some_and(word));
        if !splits_source && boundary_ok {
            seen += 1;
            if seen == target_occurrence {
                let (Source::Char { start: from, .. }, Source::Char { end: to, .. }) =
                    (positions[start], positions[end - 1])
                else {
                    return Ok(None);
                };
                if from >= to || !text.is_char_boundary(from) || !text.is_char_boundary(to) {
                    return Ok(None);
                }
                let utf16 = |byte: usize| text[..byte].encode_utf16().count();
                let Ok(selected) = page.select(utf16(from), utf16(to)) else {
                    return Ok(None);
                };
                if selected.quads.is_empty() {
                    return Ok(None);
                }
                let mut matched_text = String::new();
                let mut last_src: Option<Source> = None;
                for &src in &positions[start..end] {
                    if last_src == Some(src) {
                        continue;
                    }
                    last_src = Some(src);
                    match src {
                        Source::Char { start, end } => matched_text.push_str(&text[start..end]),
                        Source::Space { .. } => matched_text.push(' '),
                    }
                }
                return Ok(Some(Found {
                    quads: selected.quads.clone(),
                    text: matched_text,
                }));
            }
        }
        cursor = start + needle.len().max(1);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

    fn page(name: &str) -> Value {
        let corpus: Value =
            serde_json::from_str(include_str!("../../selection/engine.json")).unwrap();
        corpus[name].clone()
    }

    fn with_char_widths(mut data: Value) -> Value {
        let mut widths = serde_json::Map::new();
        if let Some(items) = data["content"]["items"].as_array_mut() {
            for item in items {
                let Some(text) = item.get("str").and_then(Value::as_str).map(str::to_owned) else {
                    continue;
                };
                for ch in text.chars() {
                    let width = if ch.general_category_group() == GeneralCategoryGroup::Mark {
                        0
                    } else {
                        500
                    };
                    widths.entry(ch.to_string()).or_insert(json!(width));
                }
                if text.contains(' ')
                    && let Some(obj) = item.as_object_mut()
                {
                    obj.entry("spaceWidth").or_insert(json!(6.0));
                }
            }
        }
        if let Some(styles) = data["content"]["styles"].as_object_mut() {
            for style in styles.values_mut() {
                if let Some(obj) = style.as_object_mut() {
                    obj.entry("charWidths")
                        .or_insert_with(|| Value::Object(widths.clone()));
                }
            }
        }
        data
    }

    fn synthetic_page(items: Vec<Value>) -> Value {
        with_char_widths(json!({
            "kind": "text",
            "content": {
                "items": items,
                "styles": {
                    "f0": {
                        "fontFamily": "sans-serif",
                        "ascent": 0.8,
                        "descent": -0.2,
                        "vertical": false
                    }
                }
            }
        }))
    }

    fn ltr_item(text: &str, x: f64, y: f64, width: f64, has_eol: bool) -> Value {
        json!({
            "str": text,
            "dir": "ltr",
            "transform": [20.0, 0.0, 0.0, 20.0, x, y],
            "width": width,
            "height": 20.0,
            "fontName": "f0",
            "hasEOL": has_eol
        })
    }

    #[test]
    fn the_nth_match_is_marked_by_its_own_quads() {
        let first = find(page("plain"), "F", 1, false, false).unwrap().unwrap();
        let second = find(page("plain"), "f", 2, false, false).unwrap().unwrap();
        assert_eq!(first.text, "f");
        assert!(!first.quads.is_empty());
        assert_ne!(first.quads, second.quads);
        assert!(find(page("plain"), "F", 1, true, false).unwrap().is_none());
        assert!(find(page("plain"), "f", 3, false, false).unwrap().is_none());
        assert!(
            find(page("plain"), "ice", 1, false, true)
                .unwrap()
                .is_none()
        );
        let word = find(page("mixed"), "abc", 1, false, true).unwrap().unwrap();
        assert_eq!(word.text, "abc");
    }

    #[test]
    fn matches_passage_across_line_break_with_quads_on_both_lines() {
        let data = synthetic_page(vec![
            ltr_item("First line", 40.0, 700.0, 100.0, true),
            ltr_item("second line", 40.0, 670.0, 110.0, false),
        ]);
        let found = find(data, "  line   second  ", 1, false, true)
            .unwrap()
            .expect("should match across line break");
        assert_eq!(found.text, "line second");
        assert_eq!(
            found.quads.len(),
            2,
            "match across two lines must produce one quad per line"
        );
    }

    #[test]
    fn non_overlapping_whole_word_underscore_and_unicode_folding() {
        // Non-overlapping: "aa" in "aaa" matches only once.
        let overlap = synthetic_page(vec![ltr_item("aaa", 40.0, 700.0, 30.0, false)]);
        assert!(
            find(overlap.clone(), "aa", 1, false, false)
                .unwrap()
                .is_some()
        );
        assert!(find(overlap, "aa", 2, false, false).unwrap().is_none());

        // Underscore is a word character.
        let under = synthetic_page(vec![ltr_item("foo_bar foo", 40.0, 700.0, 110.0, false)]);
        let first_word = find(under.clone(), "foo", 1, false, true)
            .unwrap()
            .expect("standalone foo should match");
        assert_eq!(first_word.text, "foo");
        assert!(find(under, "foo", 2, false, true).unwrap().is_none());

        // As in the search: an apostrophe or a mark joins a word, and Han has no word gaps.
        for (text, query, before) in [
            ("art\u{2019}s art", "art", "art\u{2019}s "),
            ("art's art", "art", "art's "),
            ("e\u{301}a e", "e", "e\u{301}a "),
            ("\u{65e5}\u{672c}\u{8a9e}", "\u{672c}", "\u{65e5}"),
        ] {
            let page = synthetic_page(vec![ltr_item(text, 40.0, 700.0, 90.0, false)]);
            let found = find(page.clone(), query, 1, false, true).unwrap().unwrap();
            let start = before.encode_utf16().count();
            let expected = Inventory::from_data(page.clone()).unwrap();
            let expected = expected.select(start, start + 1).unwrap().quads[0][0];
            assert_eq!(found.quads[0][0], expected, "{text}");
            assert!(
                find(page, query, 2, false, true).unwrap().is_none(),
                "{text}"
            );
        }

        // Final sigma, expanding fold (İ -> i + U+0307), and non-BMP offsets.
        let greek = synthetic_page(vec![ltr_item(
            "στην οδός Αθηνάς",
            40.0,
            700.0,
            160.0,
            false,
        )]);
        let found = find(greek, "ΟΔΌΣ", 1, false, true).unwrap().unwrap();
        assert_eq!(found.text, "οδός");

        let turkish = synthetic_page(vec![ltr_item(
            "\u{0130}stanbul beta",
            40.0,
            700.0,
            140.0,
            false,
        )]);
        assert_eq!(
            find(turkish.clone(), "\u{0130}STANBUL", 1, false, false)
                .unwrap()
                .unwrap()
                .text,
            "\u{0130}stanbul"
        );
        assert_eq!(
            find(turkish.clone(), "beta", 1, false, false)
                .unwrap()
                .unwrap()
                .text,
            "beta"
        );
        // Never match half of a multi-unit folded source character.
        assert!(find(turkish, "i", 1, false, false).unwrap().is_none());

        let astral = synthetic_page(vec![ltr_item(
            "\u{1D49C}lpha beta",
            40.0,
            700.0,
            120.0,
            false,
        )]);
        assert_eq!(
            find(astral.clone(), "beta", 1, false, false)
                .unwrap()
                .unwrap()
                .text,
            "beta"
        );
        assert_eq!(
            find(astral, "\u{1D49C}lpha", 1, false, false)
                .unwrap()
                .unwrap()
                .text,
            "\u{1D49C}lpha"
        );
    }

    #[test]
    fn handles_split_word_runs_and_visual_word_gaps_on_real_and_synthetic_pdfs() {
        // Contiguous runs forming one word ("Ab" + "laut") stay joined.
        let split = synthetic_page(vec![
            ltr_item("Ab", 40.0, 700.0, 20.0, false),
            ltr_item("laut", 60.0, 700.0, 40.0, false),
        ]);
        let joined = find(split.clone(), "Ablaut", 1, false, true)
            .unwrap()
            .expect("contiguous split word must match");
        assert_eq!(joined.text, "Ablaut");
        assert_eq!(joined.quads.len(), 2);
        assert!(find(split, "Ab laut", 1, false, false).unwrap().is_none());

        // Visually separated runs on the same baseline without an explicit space item get separated.
        let gapped = synthetic_page(vec![
            ltr_item("Alpha", 0.0, 700.0, 40.0, false),
            ltr_item("beta", 50.0, 700.0, 40.0, false),
        ]);
        let separated = find(gapped.clone(), " alpha   beta ", 1, false, true)
            .unwrap()
            .expect("visually separated runs must match with space");
        assert_eq!(separated.text, "Alpha beta");
        assert_eq!(separated.quads.len(), 2);
        assert!(
            find(gapped, "Alphabeta", 1, false, false)
                .unwrap()
                .is_none()
        );

        // Real engine fixtures from search-text.json where words are split across runs.
        let corpus: Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/search-text.json")).unwrap();
        let pages = corpus["pages"].as_array().unwrap();

        let adversarial = pages
            .iter()
            .find(|p| {
                p["name"] == "tests/fixtures/pdf-text/adversarial-columns.pdf"
                    && p["line"].as_str().unwrap().contains("A01 at the o")
            })
            .unwrap();
        let line: Value = serde_json::from_str(adversarial["line"].as_str().unwrap()).unwrap();
        // Without charWidths, mid-run glyph boundaries are unknown: return None rather than marking wrong quads.
        assert!(
            find(line[1].clone(), "oXce", 1, false, true)
                .unwrap()
                .is_none()
        );
        // With charWidths (as text_query requests), the split word matches across all 3 runs.
        let found = find(with_char_widths(line[1].clone()), "oXce", 1, false, true)
            .unwrap()
            .expect("real PDF word split across 3 runs must match");
        assert_eq!(found.text, "oXce");
        assert_eq!(found.quads.len(), 3);

        let arabic = pages
            .iter()
            .find(|p| p["name"] == "tests/fixtures/browser/rtl-ocr/sources/arabic.pdf")
            .unwrap();
        let line: Value = serde_json::from_str(arabic["line"].as_str().unwrap()).unwrap();
        let found = find(with_char_widths(line[1].clone()), "السلام", 1, false, true)
            .unwrap()
            .expect("real RTL PDF word split into single-letter runs must match");
        assert_eq!(found.text, "السلام");
        assert_eq!(found.quads.len(), 6);
    }

    #[test]
    fn returns_not_found_when_match_ends_inside_a_grapheme_cluster() {
        let combining = synthetic_page(vec![ltr_item("Cafe\u{0301}", 40.0, 700.0, 60.0, false)]);
        assert!(
            find(combining, "Cafe", 1, false, false).unwrap().is_none(),
            "must return None rather than marking a wrong range or erroring"
        );
    }
}
