//! The text a markup covers (`createTextMarkupFromText`): the n-th match of the asked text on a page's
//! text layer, as the PDF quads a selection of it has. Read off the UI thread from the tab's revision;
//! the markup itself is added on the UI thread, guarded by that revision.
use crate::{search::Hit, selection::Inventory};
use serde_json::Value;

pub struct Found {
    pub quads: Vec<[f64; 8]>,
    pub text: String,
}

/// Only Search counts occurrences. Never substitute another match when placement fails.
pub fn place(data: Value, hit: &Hit) -> Result<Option<Found>, String> {
    let mut page = Inventory::from_data(data)?;
    Ok(page.markup_quads(hit).map(|quads| Found {
        quads,
        text: hit
            .excerpt
            .matched
            .replace(crate::search::text::BROKEN_LINE, "-")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    }))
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

    fn hit(before: &str, matched: &str, after: &str, index: usize) -> Hit {
        let start_offset = before.encode_utf16().count();
        Hit {
            page_number: 1,
            page_match_index: index,
            match_index: index,
            start_offset,
            end_offset: start_offset + matched.encode_utf16().count(),
            excerpt: crate::search::Excerpt {
                before: before.into(),
                matched: matched.into(),
                after: after.into(),
                prefix: false,
                suffix: false,
            },
        }
    }

    #[test]
    fn external_search_occurrence_marks_the_third_word() {
        use super::super::{
            Caller, Cancel, Context,
            tests::{applied_actions, identity, tool},
        };
        use crate::assistant::workspace::double::{Fake, tab};
        let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
        let text = "oak oak oak";
        let data = synthetic_page(vec![ltr_item(text, 40., 700., 110., false)]);
        let inventory = Inventory::from_data(data.clone()).unwrap();
        *fake.page_data.lock().unwrap() = Some(data);
        fake.page_texts.lock().unwrap().insert(1, text.into());
        let cx = Context {
            identity: &identity(),
            caller: Caller::External,
            workspace: &fake,
            cancel: &Cancel::default(),
        };
        let search = tool(
            &cx,
            "evb_search_document",
            json!({"query":"oak","pages":[1],"matchCase":true,"wholeWord":true}),
        );
        let hit = &search["structuredContent"]["results"][2];
        assert_eq!(hit["pageMatchIndex"], 2);
        assert_eq!(hit["occurrence"], 3);
        tool(
            &cx,
            "evb_run_action",
            json!({"id":"annotation.create_text_markup","input":{
                "text":"oak", "page":hit["pageNumber"], "occurrence":hit["occurrence"],
                "matchCase":true, "wholeWord":true, "markup":"highlight"
            }}),
        );
        assert_eq!(
            applied_actions(&fake)[0].1["quads"],
            json!(inventory.select(8, 11).unwrap().quads)
        );
    }

    #[test]
    fn permanent_marks_follow_the_index_even_when_a_later_spelling_is_literal() {
        for (data, first, second, ranges) in [
            (
                synthetic_page(vec![
                    ltr_item("e-", 40., 700., 20., true),
                    ltr_item("mail e-mail", 40., 670., 110., false),
                ]),
                "e\u{ad}mail",
                "e-mail",
                [(0, 7), (8, 14)],
            ),
            (
                synthetic_page(vec![ltr_item("oﬃce office", 40., 700., 110., false)]),
                "oﬃce",
                "office",
                [(0, 4), (5, 11)],
            ),
        ] {
            use super::super::{
                Caller, Cancel, Context,
                tests::{applied_actions, identity, tool},
            };
            use crate::assistant::workspace::double::{Fake, tab};
            let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
            let inventory = Inventory::from_data(data.clone()).unwrap();
            *fake.page_data.lock().unwrap() = Some(data);
            *fake.indexed_hits.lock().unwrap() = Some(vec![
                hit("", first, &format!(" {second}"), 0),
                hit(&format!("{first} "), second, "", 1),
            ]);
            let cx = Context {
                identity: &identity(),
                caller: Caller::External,
                workspace: &fake,
                cancel: &Cancel::default(),
            };
            for (index, (from, to)) in ranges.into_iter().enumerate() {
                tool(
                    &cx,
                    "evb_run_action",
                    json!({"id":"annotation.mark_text",
                    "input":{"text":second, "page":1, "occurrence":index + 1, "markup":"highlight"}}),
                );
                let applied = applied_actions(&fake);
                assert_eq!(applied.len(), index + 1);
                assert_eq!(
                    applied[index].1["quads"],
                    json!(inventory.select(from, to).unwrap().quads)
                );
            }
        }
    }

    #[test]
    fn a_shifted_or_unresolved_hit_is_never_sent_to_the_writer() {
        let data = page("plain");
        let first = place(data.clone(), &hit("o", "f", "fice", 0))
            .unwrap()
            .unwrap();
        let second = place(data.clone(), &hit("of", "f", "ice", 1))
            .unwrap()
            .unwrap();
        assert_ne!(first.quads, second.quads);
        assert!(place(data, &hit("o", "f", "ice", 0)).unwrap().is_none());
        let combining = synthetic_page(vec![ltr_item("Cafe\u{0301}", 40., 700., 60., false)]);
        assert!(
            place(combining, &hit("", "Cafe", "\u{0301}", 0))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn the_source_map_keeps_gaps_line_breaks_and_unicode_offsets() {
        for (items, found, text, count) in [
            (
                vec![
                    ltr_item("First line", 40., 700., 100., true),
                    ltr_item("second line", 40., 670., 110., false),
                ],
                hit("First ", "line\nsecond", " line", 0),
                "line second",
                2,
            ),
            (
                vec![
                    ltr_item("Ab", 40., 700., 20., false),
                    ltr_item("laut", 60., 700., 40., false),
                ],
                hit("", "Ablaut", "", 0),
                "Ablaut",
                2,
            ),
            (
                vec![
                    ltr_item("Alpha", 0., 700., 40., false),
                    ltr_item("beta", 50., 700., 40., false),
                ],
                hit("", "Alpha beta", "", 0),
                "Alpha beta",
                2,
            ),
            (
                vec![ltr_item("𝒜lpha beta", 40., 700., 100., false)],
                hit("𝒜lpha ", "beta", "", 0),
                "beta",
                1,
            ),
        ] {
            let found = place(synthetic_page(items), &found).unwrap().unwrap();
            assert_eq!(found.text, text);
            assert_eq!(found.quads.len(), count);
        }
    }

    #[test]
    fn real_split_runs_need_reliable_endpoints() {
        let corpus: Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/search-text.json")).unwrap();
        let pages = corpus["pages"].as_array().unwrap();
        let spaces = regex::Regex::new(r"\s+").unwrap();
        for (name, word, count) in [
            ("tests/fixtures/pdf-text/adversarial-columns.pdf", "oXce", 3),
            (
                "tests/fixtures/browser/rtl-ocr/sources/arabic.pdf",
                "السلام",
                6,
            ),
        ] {
            let line = pages
                .iter()
                .find(|p| {
                    p["name"] == name
                        && (count == 6 || p["line"].as_str().unwrap().contains("A01 at the o"))
                })
                .unwrap();
            let data: Value = serde_json::from_str(line["line"].as_str().unwrap()).unwrap();
            let content = serde_json::from_value(data[1]["content"].clone()).unwrap();
            let mapped = crate::search::text::project(
                &content,
                crate::search::text::ViewBox::from_view([0.; 4]),
            )
            .unwrap();
            let (before, after) = mapped.text.split_once(word).unwrap();
            let mut found = hit(before, word, after, 0);
            found.excerpt.before = spaces.replace_all(before.trim_start(), " ").into_owned();
            found.excerpt.after = spaces.replace_all(after.trim_end(), " ").into_owned();
            if count == 3 {
                assert!(place(data[1].clone(), &found).unwrap().is_none());
            }
            let placed = place(with_char_widths(data[1].clone()), &found)
                .unwrap()
                .unwrap();
            assert_eq!(placed.quads.len(), count);
        }
    }
}
