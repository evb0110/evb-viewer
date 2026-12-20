//! Goldens recorded from the Electron TypeScript (`tests/fixtures/search-text.json`):
//! the engine's `visible-search` text reply for each page, what
//! `readPdfPageText` made of it, and what `streamPdfPageTexts` indexed.
use super::text::{self, Content, Entry, PageText, ViewBox};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct Golden {
    pages: Vec<GoldenPage>,
    documents: Vec<GoldenDocument>,
}

#[derive(Deserialize)]
struct GoldenPage {
    name: String,
    page: u32,
    line: String,
    result: Value,
}

#[derive(Deserialize)]
struct GoldenDocument {
    name: String,
    pages: Vec<Value>,
}

fn golden() -> Golden {
    serde_json::from_str(include_str!("../../tests/fixtures/search-text.json")).unwrap()
}

fn read(line: &str) -> (Option<Content>, ViewBox) {
    let (geometry, text, _): (Value, Value, Value) = serde_json::from_str(line).unwrap();
    let view: [f64; 4] = serde_json::from_value(geometry["view"].clone()).unwrap();
    let content = serde_json::from_value(text["content"].clone()).ok();
    (content, ViewBox::from_view(view))
}

#[test]
fn page_text_equals_the_typescript_projection() {
    let golden = golden();
    assert!(golden.pages.len() >= 40);
    for page in &golden.pages {
        let (content, view) = read(&page.line);
        let actual = text::page_text(content.as_ref(), view);
        let expected = match page.result["status"].as_str().unwrap() {
            "available" => PageText::Text {
                text: page.result["text"].as_str().unwrap().to_owned(),
                incomplete: page.result["incompleteText"] == true,
            },
            _ => PageText::Unavailable,
        };
        assert_eq!(actual, expected, "{} page {}", page.name, page.page);
    }
}

#[test]
fn indexed_text_equals_electrons_on_every_recorded_page() {
    let golden = golden();
    for document in &golden.documents {
        for indexed in &document.pages {
            let number = indexed["pageNumber"].as_u64().unwrap() as u32;
            let Some(page) = golden
                .pages
                .iter()
                .find(|page| page.name == document.name && page.page == number)
            else {
                continue;
            };
            let (content, view) = read(&page.line);
            let PageText::Text { text, .. } = text::page_text(content.as_ref(), view) else {
                assert_eq!(
                    indexed["textUnavailable"], true,
                    "{} {number}",
                    document.name
                );
                continue;
            };
            assert_eq!(
                text,
                indexed["text"].as_str().unwrap(),
                "{} {number}",
                document.name
            );
        }
    }
}

#[test]
fn every_mapped_unit_points_at_its_source_character() {
    for page in golden().pages {
        let (Some(content), view) = read(&page.line) else {
            continue;
        };
        let Ok(mapped) = text::project(&content, view) else {
            continue;
        };
        let units: Vec<u16> = mapped.text.encode_utf16().collect();
        assert_eq!(
            units.len(),
            mapped.sources.len(),
            "{} {}",
            page.name,
            page.page
        );
        for (unit, source) in units.iter().zip(&mapped.sources) {
            let Entry::Item(item) = &content.items[source.entry as usize] else {
                panic!("{} maps to a marker", page.name);
            };
            let original: Vec<u16> = item.str.encode_utf16().collect();
            assert!(source.start <= source.end && source.end as usize <= original.len());
            // A unit copied unchanged names exactly itself; a repaired item
            // or a generated separator names a span of the item.
            if source.end == source.start + 1 && original.len() > 1 {
                assert_eq!(
                    original[source.start as usize], *unit,
                    "{} {}",
                    page.name, page.page
                );
            }
        }
    }
}

#[test]
fn ocr_lines_and_djvu_zones_join_as_electron_does() {
    assert_eq!(
        text::ocr_lines_text(["\u{200f}السلام عليكم", "a hyphen-", "ated "].into_iter()),
        "السلام عليكم\na hyphenated"
    );
    let (joined, spans) = text::djvu_text(
        &[
            (Some(0), "djvu"),
            (Some(0), "win"),
            (Some(1), "next"),
            (None, ""),
        ],
        "",
    );
    assert_eq!(joined, "djvu win\nnext");
    assert_eq!(spans, vec![(0, 4), (5, 8), (9, 13)]);
    assert_eq!(text::djvu_text(&[], "plain text  \n").0, "plain text");
}

/// The worker against the real engine next to the test binary:
/// `M16_PDF=book.pdf M16_QUERY=valve cargo test -- --ignored worker_answers`.
#[test]
#[ignore = "needs evb-engine next to the test binary"]
fn worker_answers_windows_from_the_real_engine() {
    use super::{Event, Offset, Query, Request, Search, Source};
    use futures::StreamExt;
    let path = std::path::PathBuf::from(std::env::var("M16_PDF").unwrap());
    let pages: u32 = std::env::var("M16_PAGES").unwrap().parse().unwrap();
    let revision = crate::engine::file_revision(&path).unwrap();
    let (search, mut events) = Search::start(Source::Pdf { path, pages }, &revision).unwrap();
    let query = Query {
        text: std::env::var("M16_QUERY").unwrap(),
        ..Query::default()
    };
    for (generation, offset) in [(1, Offset::At(0)), (2, Offset::At(500)), (3, Offset::Last)] {
        search.query(Request {
            generation,
            query: query.clone(),
            offset,
        });
        loop {
            match futures::executor::block_on(events.next()).unwrap() {
                Event::Progress { .. } => continue,
                Event::Results {
                    generation: g,
                    window,
                    elapsed,
                    provisional,
                } => {
                    if provisional {
                        let first = window
                            .results
                            .first()
                            .map(|hit| (hit.match_index, hit.page_number));
                        println!(
                            "  provisional: {} results, first {first:?}, truncated {}, {elapsed:?}",
                            window.results.len(),
                            window.truncated
                        );
                        continue;
                    }
                    assert_eq!(g, generation);
                    let first = window
                        .results
                        .first()
                        .map(|hit| (hit.match_index, hit.page_number));
                    let last = window
                        .results
                        .last()
                        .map(|hit| (hit.match_index, hit.page_number));
                    println!(
                        "{offset:?}: {} results, first {first:?}, last {last:?}, truncated {}, {elapsed:?}",
                        window.results.len(),
                        window.truncated
                    );
                    break;
                }
                Event::Failed { message, .. } => panic!("{message}"),
            }
        }
    }
}

/// Prints view-session replies: `M16_PDF=f.pdf cargo test -- --ignored probe_view`.
#[test]
#[ignore = "needs evb-engine next to the test binary"]
fn probe_view_session_replies() {
    use crate::{engine::Reply, session::Session};
    let path = std::path::PathBuf::from(std::env::var("M16_PDF").unwrap());
    let revision = crate::engine::file_revision(&path).unwrap();
    let mut session = Session::open(path, revision).unwrap();
    let queries = [
        serde_json::json!({"kind": "page", "pageNumber": 1}),
        serde_json::json!({"kind": "structure", "pageNumber": 1}),
        serde_json::json!({"kind": "annotations", "pageNumber": 1, "intent": "display", "startIndex": 0}),
        serde_json::json!({"kind": "structure", "pageNumber": 2}),
        crate::selection::text_query(1),
        serde_json::json!({"kind": "pageIndex", "ref": {"num": 6, "gen": 0}}),
    ];
    for (generation, query) in queries.into_iter().enumerate() {
        session
            .read_viewer_data(generation as u64 + 1, query.clone())
            .unwrap();
        match crate::djvu::answer(&mut session, std::time::Duration::from_secs(20)) {
            Ok(Reply::Data { data, .. }) => {
                println!("{query}\n=> {}", serde_json::to_string(&data).unwrap())
            }
            other => println!("{query}\n=> {other:?}"),
        }
    }
}
