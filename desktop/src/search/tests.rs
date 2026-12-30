//! Goldens recorded from the Electron TypeScript (`tests/fixtures/search-text.json`):
//! the engine's `visible-search` text reply for each page, what
//! `readPdfPageText` made of it, and what `streamPdfPageTexts` indexed.
use super::text::{self, Content, Entry, PageText, ViewBox};
use serde::Deserialize;
use serde_json::Value;

fn recv_within<T: Send + 'static>(
    mut rx: futures::channel::mpsc::UnboundedReceiver<T>,
    timeout: std::time::Duration,
) -> (Option<T>, futures::channel::mpsc::UnboundedReceiver<T>) {
    use futures::StreamExt as _;
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let item = futures::executor::block_on(rx.next());
        let _ = done_tx.send((item, rx));
    });
    done_rx
        .recv_timeout(timeout)
        .expect("timed out waiting for search event")
}

#[cfg(unix)]
#[test]
fn superseding_a_running_lookup_stops_the_process_before_the_next_answer() {
    use super::*;

    let dir = tempfile::tempdir().unwrap();
    let engine = dir.path().join("search-engine");
    crate::test_exec::write_script(
        &engine,
        r#"#!/usr/bin/env python3
import json, os, pathlib, sys, time
root = pathlib.Path(__file__).parent
request = json.loads(sys.stdin.readline())
options = request["job"]["options"]
if options["op"] == "index":
    if not (root / "building").exists():
        (root / "building").touch()
        time.sleep(300)
    (root / "built").touch(exist_ok=False)
    (pathlib.Path(request["scratch"]) / "index").touch()
    print(json.dumps({"type":"result","result":{"output":"index","report":{"op":"coverage"}}}))
    sys.exit(0)
if options["query"]["query"] == "slow":
    (root / "active").write_text(str(os.getpid()))
    time.sleep(300)
else:
    try:
        os.kill(int((root / "active").read_text()), 0)
    except ProcessLookupError:
        pass
    else:
        raise RuntimeError("previous lookup still running")
report = {"op":"matches", "value":{"results":[], "truncated":False, "pageCount":1}}
print(json.dumps({"type":"result","result":{"output":None,"report":report}}))
"#,
    );
    let mut pool = Pool::default();
    let book = dir.path().join("book.pdf");
    fs::write(&book, b"original").unwrap();
    let revision = engine::file_revision(&book).unwrap();
    let source = Source::Pdf {
        grant: Grant::acquire(book.clone()).unwrap(),
        pages: 0,
    };
    let (search, receiver) = pool
        .connect(source.clone(), &revision, engine.clone())
        .unwrap();
    let (other, second) = pool.connect(source, &revision, engine).unwrap();
    let wait_for = |file| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !dir.path().join(file).exists() {
            assert!(Instant::now() < deadline, "no {file} from the engine");
            thread::sleep(Duration::from_millis(10));
        }
    };
    // Leaving the first pane cancels even a running index build. The other
    // pane can warm it from scratch and both reuse that one completed index.
    search.warm();
    wait_for("building");
    search.cancel();
    other.warm();
    wait_for("built");
    let send = |generation, text: &str| {
        search.query(Request {
            generation,
            query: Query {
                text: text.into(),
                ..Query::default()
            },
            offset: Offset::At(0),
        });
    };
    send(1, "slow");
    wait_for("active");
    // A linked pane can use the same generation. Its query stays queued.
    other.query(Request {
        generation: 1,
        query: Query {
            text: "linked".into(),
            ..Query::default()
        },
        offset: Offset::At(0),
    });
    send(2, "next");
    let (answer, receiver) = recv_within(receiver, Duration::from_secs(30));
    assert!(
        matches!(answer, Some(Event::Results { generation: 2, .. })),
        "{answer:?}"
    );
    let (linked_answer, _second) = recv_within(second, Duration::from_secs(30));
    assert!(
        matches!(linked_answer, Some(Event::Results { generation: 1, .. })),
        "{linked_answer:?}"
    );
    fs::write(&book, b"replacement book").unwrap();
    send(3, "next");
    let (answer, _) = recv_within(receiver, Duration::from_secs(30));
    assert!(
        matches!(answer, Some(Event::Failed { generation: 3, message }) if message.code == "revision")
    );
}

#[cfg(unix)]
#[test]
fn a_search_reads_the_file_again_after_its_temp_folder_was_cleaned() {
    use super::*;

    let dir = tempfile::tempdir().unwrap();
    let engine = dir.path().join("search-engine");
    crate::test_exec::write_script(
        &engine,
        r#"#!/usr/bin/env python3
import json, pathlib, sys
request = json.loads(sys.stdin.readline())
output, report = None, {"op":"matches", "value":{"results":[], "truncated":False, "pageCount":1}}
if request["job"]["options"]["op"] == "index":
    (pathlib.Path(request["scratch"]) / "index").touch()
    output, report = "index", {"op":"coverage"}
print(json.dumps({"type":"result","result":{"output":output,"report":report}}))
"#,
    );
    let scratch = Scratch::create().unwrap();
    let folder = scratch.path().to_owned();
    let book = dir.path().join("book.pdf");
    fs::write(&book, b"original").unwrap();
    let index = Index {
        source: Source::Pdf {
            grant: Grant::acquire(book.clone()).unwrap(),
            pages: 0,
        },
        revision: engine::file_revision(&book).unwrap(),
        scratch,
        engine,
        next_output: AtomicU64::new(0),
    };
    let (work, inbox) = mpsc::channel();
    let worker = thread::spawn(move || index.run(inbox));
    for generation in 1..=3 {
        let (events, mut answers) = futures::channel::mpsc::unbounded();
        let request = Request {
            generation,
            query: Query {
                text: "word".into(),
                ..Query::default()
            },
            offset: Offset::At(0),
        };
        work.send(Work {
            request: Some(request),
            placed: None,
            stop: Arc::new(AtomicBool::new(false)),
            events,
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let answer = loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or_else(|| panic!("no answer {generation}"));
            let (event, next_answers) = recv_within(answers, remaining);
            answers = next_answers;
            match event {
                Some(event @ (Event::Results { .. } | Event::Failed { .. })) => break event,
                Some(_) => {}
                None => panic!("channel closed before answer {generation}"),
            }
        };
        assert!(matches!(answer, Event::Results { .. }), "{answer:?}");
        // A cleaner takes the file, or the whole folder.
        if generation == 1 {
            fs::remove_file(folder.join("index")).unwrap();
        } else {
            fs::remove_dir_all(&folder).unwrap();
        }
    }
    drop(work);
    worker.join().unwrap();
}

#[test]
fn bad_search_input_returns_the_catalogue_key_before_indexing() {
    use super::Query;
    let regex = |text: &str| Query {
        text: text.into(),
        use_regex: true,
        ..Query::default()
    };
    for invalid in ["[", r"\p{Unknown_Property}"] {
        assert_eq!(
            regex(invalid).admissible(),
            Err("searchResults.invalidRegex")
        );
    }
    for nested in ["(a+)+", "^(ab.*c){2,}$"] {
        assert_eq!(
            regex(nested).admissible(),
            Err("searchResults.regexTooComplex")
        );
    }
    assert_eq!(
        regex(&"a".repeat(513)).admissible(),
        Err("searchResults.queryTooLong")
    );
    assert_eq!(
        Query {
            text: "𐐀".repeat(1025),
            ..Query::default()
        }
        .admissible(),
        Err("searchResults.queryTooLong")
    );
    for text in ["[", "Жёлтый", "日本語"] {
        assert!(
            Query {
                text: text.into(),
                ..Query::default()
            }
            .admissible()
            .is_ok()
        );
    }
    for text in [r#"^"hello"$"#, r"\p{Greek}+", r"[+*]+", r"page \d+"] {
        assert!(regex(text).admissible().is_ok());
    }
}

#[test]
fn non_ignored_subscribe_without_stand_in_does_not_spawn_worker() {
    if std::env::args().any(|arg| arg == "--ignored" || arg == "--include-ignored") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let grant = super::Grant::acquire(path).unwrap();
    let mut pool = super::Pool::default();
    let source = super::Source::Pdf { grant, pages: 1 };
    assert!(pool.subscribe(source, "rev-1").is_err());
    assert!(!pool.has_worker());
}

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

/// The recorded text of a page. Electron cut the one recorded word that changes its font.
fn in_one_word(text: &serde_json::Value) -> String {
    text.as_str().unwrap().replace("o X ce", "oXce")
}

#[test]
fn page_text_equals_the_typescript_projection() {
    let golden = golden();
    assert!(golden.pages.len() >= 40);
    for page in &golden.pages {
        let (content, view) = read(&page.line);
        let mut actual = text::page_text(content.as_ref(), view);
        if let PageText::Text { text, .. } = &mut actual {
            *text = text::joined(text);
        }
        let expected = match page.result["status"].as_str().unwrap() {
            "available" => PageText::Text {
                text: in_one_word(&page.result["text"]),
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
                text::joined(&text),
                in_one_word(&indexed["text"]),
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
        // A second coincident layer can still occur in the index when
        // search inserts a gap between copies. Its source is the raw item.
        let mut printed = vec![None; content.items.len()];
        content
            .printed(|i, _, _, text| {
                printed[i] = Some(text.to_owned());
                Ok(())
            })
            .unwrap();
        for (unit, source) in units.iter().zip(&mapped.sources) {
            let Entry::Item(item) = &content.items[source.entry as usize] else {
                panic!("{} maps to a marker", page.name);
            };
            let original = printed[source.entry as usize]
                .as_deref()
                .unwrap_or(&item.str);
            assert!(
                source.start <= source.end
                    && source.end as usize <= item.str.encode_utf16().count()
            );
            // A generated separator names an empty range.
            if source.end == source.start + 1 {
                let read = original.encode_utf16().nth(source.start as usize).unwrap();
                let broken = read == u16::from(b'-') && *unit == text::BROKEN_LINE as u16;
                assert!(read == *unit || broken, "{} {}", page.name, page.page);
            }
        }
    }
}

#[test]
fn ocr_lines_and_djvu_zones_join_as_electron_does() {
    assert_eq!(
        text::ocr_lines_text(["\u{200f}السلام عليكم", "a hyphen-", "ated "].into_iter()),
        "السلام عليكم\na hyphen\u{ad}ated"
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

#[test]
fn pdf_batch_schedule_preserves_early_provisional_and_ramps() {
    assert_eq!(super::pdf_batch_size(0, true), 8);
    assert_eq!(super::pdf_batch_size(1, true), 256);
    assert_eq!(super::pdf_batch_size(2, true), 256);
    assert_eq!(super::pdf_batch_size(3, true), 512);
    assert_eq!(super::pdf_batch_size(4, true), 1024);
    assert_eq!(super::pdf_batch_size(1, false), 1024);
    assert_eq!(super::pdf_batch_size(2, false), 1024);
}

#[test]
fn plan_pdf_wave_balances_workers_without_straggler_and_covers_all_pages() {
    for (pages, max_wave) in [(5, 4), (25, 4), (600, 4), (2000, 4), (5000, 4), (2000, 1)] {
        let mut next = 1u32;
        let mut batch_index = 0usize;
        let mut seen = Vec::new();
        let mut wave_sizes = Vec::new();
        while next <= pages {
            let wave = super::plan_pdf_wave(next, pages, &mut batch_index, max_wave, true);
            assert!(!wave.is_empty());
            if seen.is_empty() {
                assert_eq!(wave.len(), 1);
                assert_eq!(wave[0].len(), (pages as usize).min(super::FIRST_BATCH));
            } else {
                let min_len = wave.iter().map(Vec::len).min().unwrap();
                let max_len = wave.iter().map(Vec::len).max().unwrap();
                assert!(
                    max_len - min_len <= 1,
                    "wave for {pages}p/{max_wave}w is unbalanced: {wave:?}"
                );
            }
            wave_sizes.push(wave.iter().map(Vec::len).collect::<Vec<_>>());
            for batch in wave {
                seen.extend(batch);
            }
            next = *seen.last().unwrap() + 1;
        }
        assert_eq!(seen, (1..=pages).collect::<Vec<_>>());
        if pages == 2000 && max_wave == 4 {
            assert_eq!(wave_sizes, vec![vec![8], vec![498, 498, 498, 498]]);
        }
        if pages == 600 && max_wave == 4 {
            assert_eq!(wave_sizes, vec![vec![8], vec![148, 148, 148, 148]]);
        }
        if pages == 25 && max_wave == 4 {
            assert_eq!(wave_sizes, vec![vec![8], vec![17]]);
        }
    }
}

#[test]
fn djvu_pipeline_preserves_order_bounds_depth_skips_unavailable_and_cancels() {
    use std::collections::VecDeque;

    let available = |page: u32| !page.is_multiple_of(5);
    let queue = std::cell::RefCell::new(VecDeque::new());
    let max_depth = std::cell::Cell::new(0usize);
    let mut collected = Vec::new();
    let (res, has_in_flight) = super::pipeline_djvu_pages(
        40,
        super::DJVU_PIPELINE,
        available,
        || false,
        |page| {
            let mut q = queue.borrow_mut();
            q.push_back(page);
            max_depth.set(max_depth.get().max(q.len()));
            Ok(())
        },
        |page| {
            let front = queue.borrow_mut().pop_front();
            assert_eq!(front, Some(page));
            Ok(PageText::Text {
                text: format!("p{page}"),
                incomplete: false,
            })
        },
        |page, text| {
            collected.push((page, text));
            Ok(true)
        },
    );
    assert_eq!(res.unwrap(), 40);
    assert!(!has_in_flight);
    assert_eq!(max_depth.get(), super::DJVU_PIPELINE);
    assert_eq!(collected.len(), 40);
    for (idx, (page, text)) in collected.into_iter().enumerate() {
        let expected_page = (idx + 1) as u32;
        assert_eq!(page, expected_page);
        if available(expected_page) {
            assert_eq!(
                text,
                PageText::Text {
                    text: format!("p{expected_page}"),
                    incomplete: false
                }
            );
        } else {
            assert_eq!(text, PageText::Unavailable);
        }
    }

    // Cancellation stops immediately and reports remaining in-flight work for cancel().
    let sent = std::cell::RefCell::new(Vec::new());
    let delivered = std::cell::Cell::new(0u32);
    let (res, has_in_flight) = super::pipeline_djvu_pages(
        50,
        super::DJVU_PIPELINE,
        |_| true,
        || delivered.get() >= 3,
        |page| {
            sent.borrow_mut().push(page);
            Ok(())
        },
        |page| {
            Ok(PageText::Text {
                text: format!("p{page}"),
                incomplete: false,
            })
        },
        |_, _| {
            delivered.set(delivered.get() + 1);
            Ok(true)
        },
    );
    assert_eq!(res.unwrap_err().code, "cancelled");
    assert!(has_in_flight);
    assert!(sent.borrow().len() <= super::DJVU_PIPELINE + 3);
}

#[test]
fn collect_chunked_pages_continues_past_output_cap_and_clamps_real_page_count() {
    // 1. Multi-chunk split (simulating the engine's 16 MiB output cap mid-batch).
    let mut calls = Vec::new();
    let (pages, count) = super::collect_chunked_pages(&[1, 2, 3, 4, 5], |chunk| {
        calls.push(chunk.to_vec());
        let batch: Vec<_> = chunk
            .iter()
            .take(2)
            .map(|&p| {
                (
                    p,
                    PageText::Text {
                        text: format!("p{p}"),
                        incomplete: false,
                    },
                )
            })
            .collect();
        Ok((batch, Some(5)))
    })
    .unwrap();
    assert_eq!(calls, vec![vec![1, 2, 3, 4, 5], vec![3, 4, 5], vec![5]]);
    assert_eq!(count, Some(5));
    assert_eq!(pages.len(), 5);
    for p in 1..=5 {
        assert_eq!(
            pages[&p],
            PageText::Text {
                text: format!("p{p}"),
                incomplete: false,
            }
        );
    }

    // 2. Clamping when requested pages exceed the document's actual page count.
    let mut clamp_calls = 0usize;
    let (clamped, real_count) = super::collect_chunked_pages(&[1, 2, 3, 4], |chunk| {
        clamp_calls += 1;
        let batch: Vec<_> = chunk
            .iter()
            .copied()
            .filter(|&p| p <= 2)
            .map(|p| {
                (
                    p,
                    PageText::Text {
                        text: format!("p{p}"),
                        incomplete: false,
                    },
                )
            })
            .collect();
        Ok((batch, Some(2)))
    })
    .unwrap();
    assert_eq!(clamp_calls, 1);
    assert_eq!(real_count, Some(2));
    assert_eq!(clamped.len(), 2);
}

#[test]
fn write_record_and_pdf_line_match_expected_format_and_ignore_structure() {
    let mut buf = Vec::new();
    let sample = PageText::Text {
        text: "alpha".into(),
        incomplete: false,
    };
    super::write_record(&mut buf, 7, &sample).unwrap();
    let mut expected = Vec::new();
    expected.extend_from_slice(&7u32.to_le_bytes());
    expected.extend_from_slice(&0u32.to_le_bytes());
    expected.extend_from_slice(&5u32.to_le_bytes());
    expected.extend_from_slice(b"alpha");
    assert_eq!(buf, expected);

    let line_null = br#"[{"pageNumber":3,"view":[0,0,600,800]},{"content":{"items":[{"str":"hello","transform":[12,0,0,12,10,700],"width":30,"height":12,"hasEOL":true}],"styles":{}}},null]"#;
    let line_struct = br#"[{"pageNumber":3,"view":[0,0,600,800]},{"content":{"items":[{"str":"hello","transform":[12,0,0,12,10,700],"width":30,"height":12,"hasEOL":true}],"styles":{}}},{"role":"Document","children":[{"role":"P","mcids":[0,1,2]}]}]"#;
    assert_eq!(
        super::pdf_line(line_null).unwrap(),
        super::pdf_line(line_struct).unwrap()
    );
    assert_eq!(super::DJVU_TIMEOUT, std::time::Duration::from_secs(120));
}

#[test]
fn ocr_visibility_filtering_keeps_only_pure_uncropped_evb_ocr_pages() {
    let raw = serde_json::json!([
        {
            "pageNumber": 1,
            "evbOcrLayer": true,
            "paintedText": false,
            "hiddenText": false,
            "uncertain": null,
            "unsupported": null,
            "evbOcrLines": [{"text": "pure ocr"}]
        },
        {
            "pageNumber": 2,
            "evbOcrLayer": true,
            "paintedText": true,
            "hiddenText": false,
            "uncertain": null,
            "unsupported": null,
            "evbOcrLines": [{"text": "mixed"}]
        },
        {
            "pageNumber": 3,
            "evbOcrLayer": false,
            "paintedText": true,
            "hiddenText": false,
            "uncertain": null,
            "unsupported": null,
            "evbOcrLines": null
        }
    ]);
    let pages: Vec<super::Visibility> = serde_json::from_value(raw).unwrap();
    assert_eq!(
        pages[0]
            .pure_lines()
            .map(|l| l.iter().map(|x| x.text.as_str()).collect::<Vec<_>>()),
        Some(vec!["pure ocr"])
    );
    assert!(pages[1].pure_lines().is_none());
    assert!(pages[2].pure_lines().is_none());
}

/// Builds a valid minimal PDF containing pure EVB OCR, plain non-OCR, mixed
/// EVB+painted, and multi-batch pages for real-engine search parity checks.
fn build_mixed_ocr_fixture_pdf() -> Vec<u8> {
    let mut objs: Vec<Vec<u8>> = Vec::new();
    let mut add = |body: Vec<u8>| -> usize {
        objs.push(body);
        objs.len()
    };
    let font_id = add(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
    let pages_placeholder = add(Vec::new());
    let mut page_ids = Vec::new();
    let total_pages = 14usize;

    let utf16be_hex = |text: &str| -> String {
        let mut hex = String::with_capacity(text.len() * 4 + 2);
        hex.push('<');
        for unit in text.encode_utf16() {
            use std::fmt::Write;
            let _ = write!(hex, "{unit:04X}");
        }
        hex.push('>');
        hex
    };
    for p in 1..=total_pages {
        let contents_spec = if p == 1 {
            let hex = utf16be_hex("evbocr-alpha provisional-needle");
            let s = format!(
                "% EVB_VIEWER_OCR_LAYER_BEGIN\nq\n1 0 0 1 0 0 cm\nBT\n3 Tr\n/F1 12 Tf\n1 0 0 1 10 700 Tm\n{hex} Tj\nET\nQ\n% EVB_VIEWER_OCR_LAYER_END\n"
            );
            let id = add(format!("<< /Length {} >>\nstream\n{s}endstream", s.len()).into_bytes());
            format!("{id} 0 R")
        } else if p == 2 {
            let s = b"BT /F1 12 Tf 10 700 Td (plain-beta provisional-needle) Tj ET\n";
            let id = add(format!(
                "<< /Length {} >>\nstream\n{}endstream",
                s.len(),
                std::str::from_utf8(s).unwrap()
            )
            .into_bytes());
            format!("{id} 0 R")
        } else if p == 3 {
            let s1 = b"BT /F1 12 Tf 10 700 Td (mixed-gamma) Tj ET\n";
            let s2 = b"% EVB_VIEWER_OCR_LAYER_BEGIN\nq\n1 0 0 1 0 0 cm\nBT\n3 Tr\n/F1 12 Tf\n1 0 0 1 10 680 Tm\n(mixed-ocr-shadow) Tj\nET\nQ\n% EVB_VIEWER_OCR_LAYER_END\n";
            let id1 = add(format!(
                "<< /Length {} >>\nstream\n{}endstream",
                s1.len(),
                std::str::from_utf8(s1).unwrap()
            )
            .into_bytes());
            let id2 = add(format!(
                "<< /Length {} >>\nstream\n{}endstream",
                s2.len(),
                std::str::from_utf8(s2).unwrap()
            )
            .into_bytes());
            format!("[{id1} 0 R {id2} 0 R]")
        } else {
            let text = if p == 4 || p == 12 {
                format!("page-{p} provisional-needle")
            } else {
                format!("page-{p} filler")
            };
            let s = format!("BT /F1 12 Tf 10 700 Td ({text}) Tj ET\n");
            let id = add(format!("<< /Length {} >>\nstream\n{s}endstream", s.len()).into_bytes());
            format!("{id} 0 R")
        };
        let pid = add(format!(
            "<< /Type /Page /Parent {pages_placeholder} 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {contents_spec} >>"
        )
        .into_bytes());
        page_ids.push(pid);
    }

    let catalog_id =
        add(format!("<< /Type /Catalog /Pages {pages_placeholder} 0 R >>").into_bytes());
    let kids: String = page_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    objs[pages_placeholder - 1] =
        format!("<< /Type /Pages /Kids [{kids}] /Count {total_pages} >>").into_bytes();

    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = vec![0usize];
    for (idx, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for &off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {catalog_id} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// Verifies `evb-ocr-text-only` equals `with-evb-ocr-text` on pure EVB OCR,
/// plain non-OCR, and mixed pages, and confirms provisional-then-final ordering.
/// Run with `EVB_ENGINE_PATH=/path/to/evb-engine cargo test -- --ignored real_engine_search_preserves_ocr_plain_mixed_and_provisional_order`.
#[test]
#[ignore = "needs evb-engine via EVB_ENGINE_PATH or next to the test binary"]
fn real_engine_search_preserves_ocr_plain_mixed_and_provisional_order() {
    use super::{Event, Index, Offset, Pool, Query, Request, Source, Work, Worker};
    use futures::StreamExt;
    use std::collections::HashMap;
    use std::sync::{Arc, atomic::AtomicBool};

    let engine = std::env::var_os("EVB_ENGINE_PATH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| crate::engine::engine_path().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let pdf_path = dir.path().join("mixed-ocr-search.pdf");
    std::fs::write(&pdf_path, build_mixed_ocr_fixture_pdf()).unwrap();
    let pages: Vec<u32> = (1..=14).collect();

    // 1. Direct payload parity: `evb-ocr-text-only` == `with-evb-ocr-text`.
    let (events_tx, _events_rx) = futures::channel::mpsc::unbounded();
    let source = Source::Pdf {
        grant: crate::application::grant::Grant::acquire(pdf_path.clone()).unwrap(),
        pages: 14,
    };
    let index = Index {
        source: source.clone(),
        revision: "text-11:rev:parity".into(),
        scratch: crate::engine::Scratch::create().unwrap(),
        engine: engine.clone(),
        next_output: std::sync::atomic::AtomicU64::new(0),
    };
    let work = Work {
        request: None,
        placed: None,
        stop: Arc::new(AtomicBool::new(false)),
        events: events_tx,
    };
    let probe_worker = Worker {
        index: &index,
        work: &work,
    };
    let sidecar_a: std::sync::Mutex<Option<HashMap<u32, bool>>> = std::sync::Mutex::new(None);
    let sidecar_b: std::sync::Mutex<Option<HashMap<u32, bool>>> = std::sync::Mutex::new(None);
    let fast_subs = probe_worker.ocr_substitutions_with_payload(
        &pdf_path,
        &pages,
        "evb-ocr-text-only",
        &sidecar_a,
    );
    let full_subs = probe_worker.ocr_substitutions_with_payload(
        &pdf_path,
        &pages,
        "with-evb-ocr-text",
        &sidecar_b,
    );
    assert_eq!(fast_subs, full_subs);
    assert_eq!(
        fast_subs.keys().copied().collect::<Vec<_>>(),
        vec![1],
        "only uncropped pure EVB OCR page 1 should substitute"
    );
    assert_eq!(
        fast_subs[&1],
        PageText::Text {
            text: "evbocr-alpha provisional-needle".into(),
            incomplete: false,
        }
    );

    // 2. End-to-end Search worker: OCR-text hit, plain hit, mixed hit, and provisional->final order.
    let (search, mut receiver) = Pool::default()
        .connect(
            source,
            &crate::engine::file_revision(&pdf_path).unwrap(),
            engine,
        )
        .unwrap();

    // First query triggers cold build -> must emit provisional batches before final indexed window.
    search.query(Request {
        generation: 1,
        query: Query {
            text: "provisional-needle".into(),
            ..Query::default()
        },
        offset: Offset::At(0),
    });
    let mut provisional_pages: Vec<Vec<u32>> = Vec::new();
    let final_window = loop {
        match futures::executor::block_on(receiver.next()).unwrap() {
            Event::Placed { .. } => panic!("no placement was requested"),
            Event::Progress { .. } => continue,
            Event::Results {
                generation,
                window,
                provisional: true,
                ..
            } => {
                assert_eq!(generation, 1);
                provisional_pages.push(window.results.iter().map(|h| h.page_number).collect());
            }
            Event::Results {
                generation,
                window,
                provisional: false,
                ..
            } => {
                assert_eq!(generation, 1);
                break window;
            }
            Event::Failed { message, .. } => panic!("search failed: {message}"),
        }
    };
    assert!(
        !provisional_pages.is_empty(),
        "cold build must emit provisional results before final indexed results"
    );
    assert_eq!(
        provisional_pages[0],
        vec![1, 2, 4],
        "first 8-page batch must yield OCR page 1, plain page 2, and page 4 in order"
    );
    assert_eq!(
        final_window
            .results
            .iter()
            .map(|h| (h.match_index, h.page_number))
            .collect::<Vec<_>>(),
        vec![(0, 1), (1, 2), (2, 4), (3, 12)]
    );

    // Subsequent indexed queries verify pure OCR, plain non-OCR, and mixed EVB+painted hits.
    for (generation, needle, expected_page) in [
        (2u64, "evbocr-alpha", 1u32),
        (3u64, "plain-beta", 2u32),
        (4u64, "mixed-gamma", 3u32),
    ] {
        search.query(Request {
            generation,
            query: Query {
                text: needle.into(),
                ..Query::default()
            },
            offset: Offset::At(0),
        });
        let win = loop {
            match futures::executor::block_on(receiver.next()).unwrap() {
                Event::Placed { .. } => panic!("no placement was requested"),
                Event::Progress { .. } => continue,
                Event::Results {
                    generation: g,
                    window,
                    provisional: false,
                    ..
                } => {
                    assert_eq!(g, generation);
                    break window;
                }
                Event::Results {
                    provisional: true, ..
                } => panic!("indexed query should not emit provisional results"),
                Event::Failed { message, .. } => panic!("query {needle} failed: {message}"),
            }
        };
        assert_eq!(
            win.results
                .iter()
                .map(|h| h.page_number)
                .collect::<Vec<_>>(),
            vec![expected_page],
            "expected hit for {needle} on page {expected_page}"
        );
    }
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
    let (search, mut events) = Search::start(
        Source::Pdf {
            grant: crate::application::grant::Grant::acquire(path).unwrap(),
            pages,
        },
        &revision,
    )
    .unwrap();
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
                Event::Placed { .. } => panic!("no placement was requested"),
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

#[test]
fn only_the_document_text_budget_ends_the_index() {
    use super::{MAX_TOTAL_TEXT_BYTES, budgeted};
    let page = |len: usize| PageText::Text {
        text: "a".repeat(len),
        incomplete: false,
    };
    let mut total = MAX_TOTAL_TEXT_BYTES - 4;
    assert_eq!(budgeted(page(4), &mut total), page(4));
    assert_eq!(budgeted(page(1), &mut total), PageText::OverBudget);
    assert_eq!(total, MAX_TOTAL_TEXT_BYTES);
    let mut total = 0;
    let long = page(text::MAX_PAGE_TEXT_BYTES + 1);
    assert_eq!(budgeted(long, &mut total), PageText::Unavailable);
    assert_eq!(budgeted(page(4), &mut total), page(4));
    assert_eq!(total, 4);
}

#[test]
fn an_oversized_pdf_page_writes_a_missing_text_record_before_later_text() {
    let line = |number, text: &str| {
        serde_json::to_vec(&serde_json::json!([
            {"pageNumber": number, "view": [0, 0, 600, 800]},
            {"content": {"items": [{"str": text, "transform": [12, 0, 0, 12, 10, 700],
                "width": 30, "height": 12, "hasEOL": false}], "styles": {}}},
            null
        ]))
        .unwrap()
    };
    let mut records = Vec::new();
    for line in [
        line(1, &"a".repeat(text::MAX_PAGE_TEXT_BYTES + 1)),
        line(2, "hit"),
    ] {
        let (page, text) = super::pdf_line(&line).unwrap();
        super::write_record(&mut records, page, &text).unwrap();
    }
    assert_eq!(
        records,
        b"\x01\0\0\0\x02\0\0\0\0\0\0\0\x02\0\0\0\0\0\0\0\x03\0\0\0hit"
    );
}

#[test]
fn only_pages_read_and_empty_make_a_document_wordless() {
    let wordless = |pages: Vec<PageText>| {
        let mut records = super::Records {
            file: std::io::BufWriter::new(tempfile::tempfile().unwrap()),
            wordless: true,
        };
        for (page, text) in (1..).zip(&pages) {
            records.write(page, text).unwrap();
        }
        records.wordless
    };
    let page = |text: &str, incomplete| PageText::Text {
        text: text.into(),
        incomplete,
    };
    assert!(wordless(vec![page("", false), page(" \n", false)]));
    assert!(!wordless(vec![page("", false), page("word", false)]));
    assert!(!wordless(vec![page("", true)]), "glyphs without letters");
    assert!(!wordless(vec![page("", false), PageText::Unavailable]));
}

#[test]
fn the_index_answer_carries_what_it_could_not_take() {
    use super::Window;
    use serde_json::json;
    let window: Window = serde_json::from_value(json!({
        "results": [], "truncated": false, "pageCount": 9,
        "coverage": {"pageCount": 9, "pagesScanned": 4, "pagesWritten": 3,
            "truncated": true, "incompleteText": true, "missingTextPageSample": [2]}
    }))
    .unwrap();
    let coverage = window.coverage.unwrap();
    assert!(coverage.truncated && coverage.incomplete_text);
    assert_eq!(
        (
            coverage.pages_scanned,
            coverage.page_count,
            coverage.pages_written
        ),
        (4, 9, 3)
    );
    assert_eq!(coverage.missing_text_page_sample, vec![2]);

    let line = serde_json::to_vec(&json!([
        {"pageNumber": 1, "view": [0, 0, 600, 800]},
        {"kind": "unsupported"},
        null
    ]))
    .unwrap();
    assert_eq!(super::pdf_line(&line).unwrap(), (1, PageText::Unavailable));
}

#[test]
fn djvu_character_zones_follow_raw_text_without_guessing_boxes() {
    use super::djvu_zones;
    use serde_json::json;
    let zones: Vec<_> = "LETTER"
        .chars()
        .enumerate()
        .map(|(i, ch)| {
            json!({"type":"char", "lineId":0, "text":ch.to_string(),
            "xmin":i, "ymin":0, "xmax":i+1, "ymax":1})
        })
        .collect();
    let read = |raw| djvu_zones(&json!({"text":raw, "zones":zones}));
    let word = read("LETTER");
    assert_eq!(word.text, "LETTER");
    let place = |zone: &super::DjvuZone| (zone.found, zone.rect);
    assert_eq!(place(&word.zones[2]), ((2, 3), [2., 0., 3., 1.]));
    assert_eq!(place(&word.zones[3]), ((3, 4), [3., 0., 4., 1.]));
    let spaced = read("LET TER");
    assert_eq!(spaced.text, "LET TER");
    assert_eq!(spaced.zones[3].found, (4, 5));
    assert_eq!(spaced.zones[3].printed, 4..5);
    let mismatch = read("LETXTER");
    assert_eq!(mismatch.text, "LETXTER");
    assert!(mismatch.zones.is_empty());
}

#[test]
fn each_visible_copy_of_a_label_is_findable_at_its_own_position() {
    use serde_json::json;
    let label = "Registration marker on the reference sheet, specimen fifty.";
    let project = |heights: [f64; 3]| {
        let items = heights.map(|y| {
            json!({
                "str":label, "transform":[1,0,0,1,15,y],
                "width":220, "height":10, "hasEOL":true
            })
        });
        let content: Content = serde_json::from_value(json!({"items":items})).unwrap();
        text::project(&content, ViewBox::from_view([0., 0., 400., 400.])).unwrap()
    };
    let positions = |mapped: text::Mapped| {
        mapped
            .text
            .match_indices(label)
            .map(|(start, _)| {
                let unit = mapped.text[..start].encode_utf16().count();
                mapped.range(unit, unit + 1).unwrap().0.entry
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        positions(project([300., 300., 300.])),
        [0],
        "coincident layers"
    );
    assert_eq!(
        positions(project([300., 200., 100.])),
        [0, 1, 2],
        "separate visible lines"
    );

    // A PDF can draw all three labels with one text-show operation.
    // They have the same item origin but occupy different character ranges.
    let content: Content = serde_json::from_value(json!({"items":[{
        "str":label.repeat(3), "transform":[3,0,0,3,10,200], "width":240, "height":3
    }]}))
    .unwrap();
    let mapped = text::project(&content, ViewBox::from_view([0., 0., 400., 400.])).unwrap();
    let offsets: Vec<_> = mapped
        .text
        .match_indices(label)
        .map(|(start, _)| mapped.range(start, start + 1).unwrap().0.start)
        .collect();
    assert_eq!(offsets, [0, label.len() as u32, 2 * label.len() as u32]);
}

#[test]
fn a_refused_djvu_page_is_unavailable_but_a_changed_file_or_dead_worker_fails() {
    use super::djvu_reply;
    use crate::engine::{Error, Reply};
    let refused = |generation| {
        Some(Ok(Reply::Failed {
            generation,
            error: Error::new("failed", "corrupt text"),
        }))
    };
    let code = |reply: Result<PageText, Error>| reply.unwrap_err().code;
    assert_eq!(
        djvu_reply(3, refused(Some(3)), || Ok(())),
        Ok(PageText::Unavailable)
    );
    let changed = || Err(Error::new("stale-revision", "changed"));
    assert_eq!(
        code(djvu_reply(3, refused(Some(3)), changed)),
        "stale-revision"
    );
    for generation in [None, Some(4)] {
        assert_eq!(
            code(djvu_reply(3, refused(generation), || Ok(()))),
            "failed"
        );
    }
    let ended = Some(Err(Error::new("exited", "gone")));
    assert_eq!(code(djvu_reply(3, ended, || Ok(()))), "exited");
    assert_eq!(code(djvu_reply(3, None, || Ok(()))), "timeout");
}

/// Items as the engine reads them from small pages written for this test.
fn text_of(items: serde_json::Value) -> String {
    let content: Content = serde_json::from_value(serde_json::json!({"items": items})).unwrap();
    text::project(&content, ViewBox::from_view([0., 0., 400., 300.]))
        .unwrap()
        .text
}

#[test]
fn a_word_goes_on_through_a_change_of_font_and_ends_at_a_gap() {
    use serde_json::json;
    let item = |text: &str, x: f64, y: f64, size: f64, width: f64, font: &str, dir: &str| {
        json!({"str": text, "dir": dir, "transform": [size, 0, 0, size, x, y],
            "width": width, "height": size, "fontName": font})
    };
    let pair = |x: f64, y: f64, size: f64| {
        text_of(json!([
            item("pre", 40., 200., 20., 28.9, "plain", "ltr"),
            item("fix", x, y, size, 1.167 * size, "bold", "ltr"),
        ]))
    };
    assert_eq!(pair(68.9, 200., 20.), "prefix");
    assert_eq!(pair(68.9, 200., 12.), "prefix");
    assert_eq!(pair(74.46, 200., 20.), "pre fix", "a real gap");
    assert_eq!(pair(68.9, 207., 12.), "pre fix", "a raised note");
    assert_eq!(pair(40., 200., 20.), "pre fix", "drawn over the first");
    let rotated = |x: f64, y: f64| {
        json!({"str": "fix", "dir": "ltr", "transform": [0, 20, -20, 0, x, y],
            "width": 18., "height": 20., "fontName": "bold"})
    };
    let mut prefix = item("pre", 40., 200., 20., 28.9, "plain", "ltr");
    assert_eq!(text_of(json!([prefix, rotated(68.9, 200.)])), "pre fix");
    prefix["transform"] = json!([0, 20, -20, 0, 40, 200]);
    assert_eq!(text_of(json!([prefix, rotated(40., 228.9)])), "prefix");
    // The second piece of a right-to-left word lies to the left of the first.
    let hebrew = |x: f64| {
        text_of(json!([
            item("של", 100., 200., 20., 20., "plain", "rtl"),
            item("ום", x, 200., 20., 18., "bold", "rtl"),
        ]))
    };
    assert_eq!(hebrew(82.), "שלום");
    assert_eq!(hebrew(76.), "של ום");
    assert_eq!(hebrew(120.), "של ום");
}

#[test]
fn a_hyphen_at_a_line_end_stays_known_and_is_not_shown() {
    let soft = "exam\u{ad} \r\n ple x";
    assert_eq!(text::normalize(soft), "example x");
    assert_eq!(
        text::djvu_search_text(soft, &[(0, 4), (9, 12), (13, 14)]),
        ("example x".to_string(), vec![(0, 4), (4, 7), (8, 9)])
    );
    let read = text::normalize("COVID- \r\n 19 exam-\nple soft\u{ad}ly well-known -");
    assert_eq!(read, "COVID\u{ad}19 exam\u{ad}ple softly well-known -");
    assert_eq!(text::joined(&read), "COVID19 example softly well-known -");
    // A DjVu's words keep their places.
    let (joined, spans) =
        text::djvu_text(&[(Some(0), "exam-"), (Some(1), "ple"), (Some(1), "x")], "");
    let (found, places) = text::djvu_search_text(&joined, &spans);
    assert_eq!(found, "exam\u{ad}ple x");
    assert_eq!(places, [(0, 5), (5, 8), (9, 10)]);
}

#[test]
fn long_spaces_are_kept_except_around_a_hyphenated_line_break() {
    let spaces = " ".repeat(100_000);
    let raw = format!("a{spaces}long-{spaces}\r\n{spaces}word");
    assert_eq!(text::normalize(&raw), format!("a{spaces}long\u{ad}word"));
}

#[test]
fn a_replaced_pdf_fails_before_the_first_extraction() {
    use super::*;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.pdf");
    fs::write(&path, b"original").unwrap();
    let revision = engine::file_revision(&path).unwrap();
    let grant = Grant::acquire(path.clone()).unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"replaced").unwrap();
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(engine::file_revision(&path).unwrap(), revision);
    let (search, events) = Pool::default()
        .connect(Source::Pdf { grant, pages: 1 }, &revision, PathBuf::new())
        .unwrap();
    search.query(Request {
        generation: 1,
        query: Query {
            text: "replacement".into(),
            ..Query::default()
        },
        offset: Offset::At(0),
    });
    let (first, _) = recv_within(events, Duration::from_secs(30));
    assert!(matches!(first, Some(Event::Failed {message, ..}) if message.code == "revision"));
}

#[test]
fn cached_djvu_rejects_replaced_book_or_component() {
    use super::*;
    for replace_component in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let book = dir.path().join("book.djvu");
        let part = dir.path().join("part.djvu");
        fs::write(&book, b"index").unwrap();
        fs::write(&part, b"page").unwrap();
        let revision = engine::file_revision(&book).unwrap();
        let index = Index {
            source: Source::Djvu {
                grant: Grant::acquire(book.clone()).unwrap(),
                revision: revision.clone(),
                components: vec![(
                    engine::ComponentGrant {
                        name: "part.djvu".into(),
                        path: part.clone(),
                    },
                    crate::store::witness::path_fact(&part).unwrap().unwrap(),
                )]
                .into(),
            },
            revision,
            scratch: Scratch::create().unwrap(),
            engine: PathBuf::new(),
            next_output: AtomicU64::new(0),
        };
        index.check_source().unwrap();
        let replaced = if replace_component { part } else { book };
        fs::remove_file(&replaced).unwrap();
        fs::write(&replaced, b"replacement").unwrap();
        assert!(index.check_source().is_err());
    }
}

#[test]
fn cancelling_during_a_silent_djvu_page_interrupts_the_wait() {
    use super::*;
    let stop = AtomicBool::new(false);
    let (_tx, rx) = mpsc::channel::<()>();
    let answer = wait_djvu_page(&stop, |timeout| {
        assert!(timeout <= Duration::from_millis(50));
        stop.store(true, Ordering::Relaxed);
        rx.recv_timeout(timeout).ok()
    });
    assert!(matches!(answer, Err(error) if error.code == "cancelled"));
}

#[test]
fn printed_repetitions_without_geometry_keep_both_copies() {
    let raw = "ACGT".repeat(80);
    assert_eq!(text::ocr_lines_text([raw.as_str()].into_iter()), raw);
    assert_eq!(
        text::djvu_search_text(&raw, &[(160, 320)]),
        (raw, vec![(160, 320)])
    );
}
