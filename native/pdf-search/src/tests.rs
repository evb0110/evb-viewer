use super::*;
use std::io::Cursor;

const REVISION: &str = "test-revision";

struct SpyReader {
    inner: Cursor<Vec<u8>>,
    bytes_read: usize,
    read_calls: usize,
}

impl Read for SpyReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buf)?;
        self.read_calls += 1;
        self.bytes_read += count;
        Ok(count)
    }
}

impl Seek for SpyReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

fn push_raw_page_record(buf: &mut Vec<u8>, page_number: u32, flags: u32, payload: &[u8]) {
    buf.extend_from_slice(&page_number.to_le_bytes());
    buf.extend_from_slice(&flags.to_le_bytes());
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(payload);
}

fn push_page_record(buf: &mut Vec<u8>, page_number: u32, text: Option<&str>) {
    match text {
        Some(text) => {
            push_raw_page_record(buf, page_number, PAGE_RECORD_FLAG_TEXT, text.as_bytes())
        }
        None => push_raw_page_record(buf, page_number, PAGE_RECORD_FLAG_OVER_BUDGET, &[]),
    }
}

fn push_incomplete_page_record(buf: &mut Vec<u8>, page_number: u32, text: &str) {
    push_raw_page_record(
        buf,
        page_number,
        PAGE_RECORD_FLAG_INCOMPLETE_TEXT,
        text.as_bytes(),
    );
}

fn encode_pages(pages: &[(u32, &str)]) -> Vec<u8> {
    let mut buf = Vec::new();
    for &(page_number, text) in pages {
        push_page_record(&mut buf, page_number, Some(text));
    }
    buf
}

fn encode_request(header: &serde_json::Value, payload: &[u8]) -> Vec<u8> {
    let header_bytes = serde_json::to_vec(header).expect("serialize header");
    let mut request = Vec::with_capacity(REQUEST_PREFIX_SIZE + header_bytes.len() + payload.len());
    request.extend_from_slice(REQUEST_MAGIC);
    request.extend_from_slice(&REQUEST_VERSION.to_le_bytes());
    request.extend_from_slice(&(header_bytes.len() as u32).to_le_bytes());
    request.extend_from_slice(&header_bytes);
    request.extend_from_slice(payload);
    request
}

fn build_index(page_count: u32, pages: &[(u32, &str)]) -> SearchIndex {
    read_binary_pages(
        &encode_pages(pages),
        Some(page_count),
        REVISION,
        TextBudget::default(),
    )
    .expect("build index")
}

fn options(query: &str) -> SearchOptions {
    SearchOptions {
        query: query.to_string(),
        limit: MAX_RESULT_LIMIT,
        context_chars: 24,
        result_offset: Some(0),
        match_case: false,
        whole_word: false,
        use_regex: false,
        pages: None,
    }
}

fn offsets(response: &SearchResponse) -> Vec<(u32, usize, usize)> {
    response
        .results
        .iter()
        .map(|result| (result.page_number, result.start_offset, result.end_offset))
        .collect()
}

#[test]
fn matches_the_shared_conformance_corpus() {
    let corpus: serde_json::Value = serde_json::from_str(include_str!(
        "../../../packages/contracts/searchConformanceCorpus.json"
    ))
    .expect("parse search conformance corpus");
    for case in corpus["cases"].as_array().expect("corpus cases") {
        let text = case["text"].as_str().expect("text");
        let query = case["query"].as_str().expect("query");
        let match_case = case["options"]["matchCase"].as_bool().unwrap_or(false);
        let whole_word = case["options"]["wholeWord"].as_bool().unwrap_or(false);
        let use_regex = case["options"]["useRegex"].as_bool().unwrap_or(false);
        let mut search_options = options(query);
        search_options.context_chars = case["contextChars"].as_u64().expect("context") as usize;
        search_options.match_case = match_case;
        search_options.whole_word = whole_word;
        search_options.use_regex = use_regex;
        let response = search_index(&mut build_index(1, &[(1, text)]), &search_options)
            .expect("search corpus case");
        let actual: Vec<_> = response
            .results
            .iter()
            .map(|result| {
                serde_json::json!({
                    "startOffset": result.start_offset,
                    "endOffset": result.end_offset,
                    "excerpt": result.excerpt,
                })
            })
            .collect();
        assert_eq!(
            serde_json::json!(actual),
            case["expectedMatches"],
            "case {}",
            case["id"]
        );

        let page_window = match_page_window(
            text,
            query,
            match_case,
            whole_word,
            use_regex,
            MAX_RESULT_LIMIT,
            Some(0),
        )
        .expect("match_page_window corpus case");
        let expected_ranges: Vec<_> = response
            .results
            .iter()
            .map(|r| (r.page_match_index, r.start_offset, r.end_offset))
            .collect();
        let actual_ranges: Vec<_> = page_window
            .matches
            .iter()
            .map(|m| (m.page_match_index, m.start_offset, m.end_offset))
            .collect();
        assert_eq!(
            actual_ranges, expected_ranges,
            "matchPage case {}",
            case["id"]
        );
        assert_eq!(page_window.match_count, expected_ranges.len());
        assert!(!page_window.truncated);
    }
}

#[test]
fn serialized_index_reads_back_for_its_revision_only() {
    let first_page = format!("first page{}", " padding".repeat(2048));
    let index = build_index(4, &[(1, &first_page), (2, ""), (4, "fourth page")]);
    let bytes = serialize_index(&index, REVISION).expect("serialize index");

    let mut loaded = load_index_bytes(&bytes, REVISION)
        .expect("read index")
        .expect("index is current");
    assert_eq!(
        loaded.coverage(),
        Coverage {
            page_count: 4,
            pages_scanned: 4,
            pages_written: 2,
            truncated: false,
            incomplete_text: false,
            missing_text_page_sample: vec![2, 3],
        }
    );
    assert_eq!(
        offsets(&search_index(&mut loaded, &options("page")).expect("search")),
        vec![(1, 6, 10), (4, 7, 11)],
    );
    assert!(load_index_bytes(&bytes, "other-revision")
        .expect("read index")
        .is_none());
    assert!(load_index_bytes(&[], REVISION)
        .expect("empty index is stale")
        .is_none());

    let mut older_format = bytes.clone();
    older_format[..8].copy_from_slice(b"EVBSIDX3");
    assert!(load_index_bytes(&older_format, REVISION)
        .expect("older format is stale")
        .is_none());
}

#[test]
fn treats_a_header_claiming_an_impossible_record_table_as_stale() {
    let valid = serialize_index(
        &build_index(4, &[(1, "first page"), (3, "third page")]),
        REVISION,
    )
    .expect("serialize index");
    let admitted = |bytes: &[u8]| {
        parse_index(Cursor::new(bytes), bytes.len(), REVISION)
            .unwrap()
            .is_some()
    };
    assert!(admitted(&valid));
    for (length, field) in [
        // A header claiming every possible record, without a table behind it.
        (HEADER_SIZE + REVISION.len(), Some((24, u32::MAX))),
        // More records than scanned pages, with real table/text bytes.
        (valid.len(), Some((12, 1))),
        // Text extent cannot escape the admitted file, including on 32-bit hosts.
        (
            valid.len(),
            Some((HEADER_SIZE + REVISION.len() + 4, u32::MAX)),
        ),
        // Text cut off after an otherwise valid table.
        (valid.len() - 3, None),
    ] {
        let mut malformed = valid[..length].to_vec();
        if let Some((offset, value)) = field {
            malformed[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        assert!(!admitted(&malformed), "length {length}, field {field:?}");
    }
}

#[test]
fn rejects_impossible_record_counts_before_reading_past_the_fixed_header() {
    let valid = serialize_index(&build_index(1, &[(1, "x")]), REVISION).unwrap();
    let mut no_text = valid.clone();
    no_text.pop();
    let mut no_scanned_pages = valid;
    no_scanned_pages[12..16].copy_from_slice(&0u32.to_le_bytes());

    for (reason, bytes) in [
        ("table fits but its text does not", no_text),
        ("one table entry but no scanned pages", no_scanned_pages),
    ] {
        let len = bytes.len();
        let mut reader = SpyReader {
            inner: Cursor::new(bytes),
            bytes_read: 0,
            read_calls: 0,
        };
        assert!(parse_index(&mut reader, len, REVISION).unwrap().is_none());
        assert_eq!(reader.bytes_read, 32, "{reason}");
    }
}

#[test]
fn reads_the_table_of_a_long_book_at_once() {
    let pages: Vec<_> = (1..=1000).map(|page| (page, "text")).collect();
    let bytes = serialize_index(&build_index(1000, &pages), REVISION).unwrap();
    let len = bytes.len();
    let mut reader = SpyReader {
        inner: Cursor::new(bytes),
        bytes_read: 0,
        read_calls: 0,
    };
    assert!(parse_index(&mut reader, len, REVISION).unwrap().is_some());
    assert_eq!(
        reader.read_calls, 3,
        "the header, the revision and the table"
    );
}

#[test]
fn one_byte_cache_is_current_but_unknown_flags_are_stale() {
    let mut bytes = serialize_index(&build_index(1, &[(1, "x")]), REVISION).unwrap();
    let mut index = load_index_bytes(&bytes, REVISION)
        .unwrap()
        .expect("current cache");
    assert_eq!(
        index.coverage(),
        Coverage {
            page_count: 1,
            pages_scanned: 1,
            pages_written: 1,
            truncated: false,
            incomplete_text: false,
            missing_text_page_sample: vec![],
        }
    );
    assert_eq!(
        offsets(&search_index(&mut index, &options("x")).unwrap()),
        [(1, 0, 1)]
    );

    for (flags, truncated, incomplete_text) in [
        (0u32, false, false),
        (FLAG_TRUNCATED, true, false),
        (FLAG_INCOMPLETE_TEXT, false, true),
        (FLAG_TRUNCATED | FLAG_INCOMPLETE_TEXT, true, true),
    ] {
        let mut candidate = bytes.clone();
        candidate[16..20].copy_from_slice(&flags.to_le_bytes());
        let loaded = load_index_bytes(&candidate, REVISION)
            .unwrap()
            .expect("known flags stay readable");
        let coverage = loaded.coverage();
        assert_eq!(
            (coverage.truncated, coverage.incomplete_text),
            (truncated, incomplete_text)
        );
        let json = serde_json::to_value(&coverage).unwrap();
        assert_eq!(json.get("incompleteText").is_some(), incomplete_text);
        if incomplete_text {
            assert_eq!(json["incompleteText"], true);
        }
    }

    for unknown_flags in [4u32, 7, u32::MAX] {
        bytes[16..20].copy_from_slice(&unknown_flags.to_le_bytes());
        assert!(
            load_index_bytes(&bytes, REVISION).unwrap().is_none(),
            "unknown header flags {unknown_flags}"
        );
    }

    bytes[16..20].copy_from_slice(&FLAG_INCOMPLETE_TEXT.to_le_bytes());
    bytes[28..32].copy_from_slice(&1u32.to_le_bytes());
    assert!(load_index_bytes(&bytes, REVISION).unwrap().is_none());
}

#[test]
fn duplicate_or_out_of_range_cached_page_numbers_are_stale() {
    let mut bytes = serialize_index(&build_index(2, &[(1, "x"), (2, "y")]), REVISION).unwrap();
    assert!(load_index_bytes(&bytes, REVISION).unwrap().is_some());

    let second_page_number = 32 + REVISION.len() + 8;
    for page in [1u32, 3] {
        bytes[second_page_number..second_page_number + 4].copy_from_slice(&page.to_le_bytes());
        assert!(
            load_index_bytes(&bytes, REVISION).unwrap().is_none(),
            "page {page}"
        );
    }
}

#[test]
fn truncated_cache_remains_current_and_preserves_coverage() {
    let mut pages = encode_pages(&[(1, "x")]);
    push_page_record(&mut pages, 2, None);
    let index = read_binary_pages(&pages, Some(3), REVISION, TextBudget::default()).unwrap();
    let bytes = serialize_index(&index, REVISION).unwrap();
    let mut loaded = load_index_bytes(&bytes, REVISION)
        .unwrap()
        .expect("current truncated cache");

    assert_eq!(
        loaded.coverage(),
        Coverage {
            page_count: 3,
            pages_scanned: 1,
            pages_written: 1,
            truncated: true,
            incomplete_text: false,
            missing_text_page_sample: vec![],
        }
    );
    assert_eq!(
        offsets(&search_index(&mut loaded, &options("x")).unwrap()),
        [(1, 0, 1)]
    );
}

#[cfg(all(
    any(target_arch = "aarch64", target_arch = "x86_64"),
    any(target_os = "linux", target_os = "macos")
))]
#[test]
fn cache_admission_distinguishes_320_mib_from_one_byte_over() {
    use std::ffi::{c_int, c_void};

    unsafe extern "C" {
        fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: c_int,
            flags: c_int,
            fd: c_int,
            offset: i64,
        ) -> *mut c_void;
        fn munmap(addr: *mut c_void, len: usize) -> c_int;
    }

    const CEILING: usize = 320 * 1024 * 1024;
    const PROT_READ: c_int = 1;
    const MAP_PRIVATE: c_int = 2;
    const MAP_ANONYMOUS: c_int = if cfg!(target_os = "macos") {
        0x1000
    } else {
        0x20
    };
    // The entry point takes a contiguous slice. A read-only zero mapping gives
    // it the test length without allocating or populating a 320 MiB buffer.
    // SAFETY: A null address lets the OS choose the address; this anonymous
    // mapping uses no file descriptor and reads as zero without being written.
    let mapped = unsafe {
        mmap(
            std::ptr::null_mut(),
            CEILING + 1,
            PROT_READ,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert!(
        mapped as isize != -1 && !mapped.is_null(),
        "mmap: {}",
        io::Error::last_os_error()
    );
    let (at_limit, over_limit) = {
        // SAFETY: The checked mapping supplies initialized, read-only zero
        // bytes through the end of both slices and stays mapped for their use.
        let bytes = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), CEILING + 1) };
        let classify = |bytes| {
            load_index_bytes(bytes, REVISION)
                .map(|index| index.is_none())
                .map_err(|error| error.code)
        };
        (classify(&bytes[..CEILING]), classify(bytes))
    };
    // SAFETY: Both slices are out of scope, and this is the original mapping.
    assert_eq!(unsafe { munmap(mapped, CEILING + 1) }, 0);

    assert_eq!(at_limit, Ok(true), "exact-cap cache reaches stale handling");
    assert_eq!(over_limit, Err(NativeErrorCode::TooLarge));
}

#[test]
fn page_count_defaults_to_the_pages_received() {
    let index = read_binary_pages(
        &encode_pages(&[(1, "a"), (2, ""), (3, "")]),
        None,
        REVISION,
        TextBudget::default(),
    )
    .expect("build index");
    assert_eq!(index.coverage().page_count, 3);
    assert_eq!(index.coverage().pages_written, 1);
}

#[test]
fn index_input_rejects_out_of_order_pages() {
    let error = read_binary_pages(
        &encode_pages(&[(2, "b"), (1, "a")]),
        Some(2),
        REVISION,
        TextBudget::default(),
    )
    .expect_err("pages must increase");
    assert!(error.message.contains("out of order"));
}

#[test]
fn a_page_over_the_budget_ends_the_index_as_truncated() {
    let budget = TextBudget { page: 8, total: 10 };
    let read = |payload: &[u8]| {
        read_binary_pages(payload, Some(5), REVISION, budget)
            .expect("build index")
            .coverage()
    };
    let mut reported = Vec::new();
    push_page_record(&mut reported, 1, Some("first"));
    push_page_record(&mut reported, 2, None);

    for input in [
        reported,
        encode_pages(&[(1, "first"), (2, "nine char"), (3, "x")]),
        encode_pages(&[(1, "first"), (2, "second"), (3, "x")]),
    ] {
        assert_eq!(
            read(&input),
            Coverage {
                page_count: 5,
                pages_scanned: 1,
                pages_written: 1,
                truncated: true,
                incomplete_text: false,
                missing_text_page_sample: vec![],
            }
        );
    }
}

#[test]
fn an_input_page_rejects_malformed_over_budget_records() {
    // overBudget with non-empty text
    let mut non_empty_over_budget = Vec::new();
    non_empty_over_budget.extend_from_slice(&1u32.to_le_bytes());
    non_empty_over_budget.extend_from_slice(&PAGE_RECORD_FLAG_OVER_BUDGET.to_le_bytes());
    non_empty_over_budget.extend_from_slice(&1u32.to_le_bytes());
    non_empty_over_budget.push(b'a');

    // Page following overBudget
    let mut trailing_after_over_budget = Vec::new();
    push_page_record(&mut trailing_after_over_budget, 1, None);
    push_page_record(&mut trailing_after_over_budget, 2, Some("a"));

    // Unknown flags (including combining overBudget and incompleteText)
    let mut combined_flags = Vec::new();
    push_raw_page_record(
        &mut combined_flags,
        1,
        PAGE_RECORD_FLAG_OVER_BUDGET | PAGE_RECORD_FLAG_INCOMPLETE_TEXT,
        &[],
    );
    let mut unknown_flags = Vec::new();
    push_raw_page_record(&mut unknown_flags, 1, 4, &[]);

    // Invalid UTF-8 on an incomplete-text record
    let mut invalid_utf8_incomplete = Vec::new();
    push_raw_page_record(
        &mut invalid_utf8_incomplete,
        1,
        PAGE_RECORD_FLAG_INCOMPLETE_TEXT,
        &[0xff],
    );

    // Out-of-order and post-overBudget incomplete-text records
    let mut out_of_order_incomplete = Vec::new();
    push_incomplete_page_record(&mut out_of_order_incomplete, 2, "b");
    push_incomplete_page_record(&mut out_of_order_incomplete, 1, "a");

    let mut trailing_incomplete_after_over_budget = Vec::new();
    push_page_record(&mut trailing_incomplete_after_over_budget, 1, None);
    push_incomplete_page_record(&mut trailing_incomplete_after_over_budget, 2, "a");

    // Truncated header
    let truncated_header = vec![1, 0, 0, 0];

    for payload in [
        non_empty_over_budget,
        trailing_after_over_budget,
        combined_flags,
        unknown_flags,
        invalid_utf8_incomplete,
        out_of_order_incomplete,
        trailing_incomplete_after_over_budget,
        truncated_header,
    ] {
        let error = read_binary_pages(&payload, None, REVISION, TextBudget::default())
            .expect_err("malformed page record");
        assert_eq!(error.code, NativeErrorCode::InvalidRequest);
    }
}

#[test]
fn a_caller_budget_must_stay_within_the_ceilings() {
    assert_eq!(
        TextBudget::validated(Some(8 * 1024 * 1024), None)
            .expect("in range")
            .page,
        8 * 1024 * 1024
    );
    for refused in [0, MAX_PAGE_TEXT_BYTES + 1] {
        assert_eq!(
            TextBudget::validated(Some(refused), None)
                .expect_err("out of range")
                .code,
            NativeErrorCode::TooLarge
        );
    }
    for refused in [0, MAX_TOTAL_TEXT_BYTES + 1] {
        assert_eq!(
            TextBudget::validated(None, Some(refused))
                .expect_err("out of range")
                .code,
            NativeErrorCode::TooLarge
        );
    }
}

#[test]
fn regex_queries_match_over_normalized_text() {
    let mut index = build_index(1, &[(1, "Chapter 12, chapter 7 and CHAPTER nine")]);
    let mut search_options = options(r"chapter \d+");
    search_options.use_regex = true;
    assert_eq!(
        offsets(&search_index(&mut index, &search_options).expect("search")),
        vec![(1, 0, 10), (1, 12, 21)],
    );
    search_options.match_case = true;
    assert_eq!(
        offsets(&search_index(&mut index, &search_options).expect("search")),
        vec![(1, 12, 21)],
    );
}

#[test]
fn whole_words_preserve_long_s_alternatives_and_adjacent_boundaries() {
    for (text, query, regex, expected) in [
        (
            "Baptiſtæ venerit feſtum",
            "festum",
            false,
            vec![(1, 17, 23)],
        ),
        ("abc ab", "ab|abc", true, vec![(1, 0, 3), (1, 4, 6)]),
        (
            "co co,co",
            "co",
            false,
            vec![(1, 0, 2), (1, 3, 5), (1, 6, 8)],
        ),
    ] {
        let mut search_options = options(query);
        search_options.use_regex = regex;
        search_options.whole_word = true;
        let response = search_index(&mut build_index(1, &[(1, text)]), &search_options)
            .expect("search whole words");
        assert_eq!(offsets(&response), expected, "query {query} on {text}");
    }
}

#[test]
fn case_sensitive_presentation_folds_preserve_the_source_glyph_and_utf16_range() {
    for (glyph, query) in [
        ("ſ", "s"),
        ("ﬀ", "ff"),
        ("ﬁ", "fi"),
        ("ﬂ", "fl"),
        ("ﬃ", "ffi"),
        ("ﬄ", "ffl"),
        ("ﬅ", "st"),
        ("ﬆ", "st"),
    ] {
        let text = format!("😀 {glyph}");
        let mut search_options = options(query);
        search_options.match_case = true;
        let response = search_index(&mut build_index(1, &[(1, &text)]), &search_options).unwrap();
        assert_eq!(offsets(&response), [(1, 3, 4)], "glyph {glyph}");
        assert_eq!(response.results[0].excerpt.matched_text, glyph);

        let window = match_page_window(&text, query, true, false, false, 1, Some(0)).unwrap();
        assert_eq!(window.match_count, 1, "glyph {glyph}");
        let [hit] = window.matches.as_slice() else {
            panic!("expected one match for {glyph}");
        };
        assert_eq!(
            (hit.page_match_index, hit.start_offset, hit.end_offset),
            (0, 3, 4),
            "glyph {glyph}"
        );
    }
}

#[test]
fn invalid_regex_is_an_invalid_request() {
    let mut search_options = options("(unclosed");
    search_options.use_regex = true;
    let error = search_index(&mut build_index(1, &[(1, "text")]), &search_options)
        .expect_err("invalid regex");
    assert_eq!(error.code, NativeErrorCode::InvalidRequest);
}

#[test]
fn empty_regex_matches_are_skipped() {
    let mut search_options = options("x*");
    search_options.use_regex = true;
    assert_eq!(
        offsets(
            &search_index(&mut build_index(1, &[(1, "axxb")]), &search_options).expect("search")
        ),
        vec![(1, 1, 3)],
    );
}

#[test]
fn page_filter_and_result_limit_bound_the_response() {
    let mut index = build_index(3, &[(1, "alpha"), (2, "alpha alpha"), (3, "alpha")]);
    let mut search_options = options("alpha");
    search_options.pages = Some(BTreeSet::from([2, 3]));
    assert_eq!(
        offsets(&search_index(&mut index, &search_options).expect("search")),
        vec![(2, 0, 5), (2, 6, 11), (3, 0, 5)],
    );
    search_options.limit = 2;
    let response = search_index(&mut index, &search_options).expect("search");
    assert!(response.truncated);
    assert_eq!(response.results.len(), 2);
}

#[test]
fn builds_excerpt_with_javascript_whitespace_rules() {
    let response = search_index(
        &mut build_index(1, &[(1, "\u{feff}\u{85}Needle\u{85}\u{feff}")]),
        &options("Needle"),
    )
    .expect("search whitespace excerpt");
    assert_eq!(response.results.len(), 1);
    assert_eq!(response.results[0].excerpt.before, "\u{85}");
    assert_eq!(response.results[0].excerpt.after, "\u{85}");
}

#[test]
fn context_keeps_the_original_utf16_surrogate_boundary_rules() {
    let mut search_options = options("x");
    search_options.context_chars = 1;
    // Rounding down to keep the leading pair whole reaches the text start, so
    // there is no prefix; one more unit before it leaves a prefix.
    for (text, prefix) in [("😀x😀", false), ("a😀x😀", true)] {
        let response = search_index(&mut build_index(1, &[(1, text)]), &search_options)
            .expect("search surrogate context");
        let start = text.encode_utf16().count() - 3;
        assert_eq!(offsets(&response), vec![(1, start, start + 1)]);
        assert_eq!(
            response.results[0].excerpt,
            SearchExcerpt {
                prefix,
                suffix: true,
                before: "😀".to_string(),
                matched_text: "x".to_string(),
                after: String::new(),
            }
        );
    }
}

#[test]
fn repeated_ligature_ranges_keep_original_offsets_and_snippets() {
    let mut search_options = options("(?:f|é|각)");
    search_options.use_regex = true;
    search_options.context_chars = 1;
    let response = search_index(
        &mut build_index(1, &[(1, "😀 ﬃ e\u{301} 각 ﬃ!")]),
        &search_options,
    )
    .expect("search changed and unchanged spans");
    let expected = [
        (3, 4, "ﬃ"),
        (3, 4, "ﬃ"),
        (5, 7, "e\u{301}"),
        (8, 11, "각"),
        (12, 13, "ﬃ"),
        (12, 13, "ﬃ"),
    ];
    assert_eq!(response.results.len(), expected.len());
    for (index, (result, (start, end, matched))) in
        response.results.iter().zip(expected).enumerate()
    {
        assert_eq!(
            (result.page_number, result.start_offset, result.end_offset),
            (1, start, end)
        );
        assert_eq!(
            (result.match_index, result.page_match_index),
            (index, index)
        );
        assert_eq!(
            serde_json::to_value(&result.excerpt).unwrap(),
            serde_json::json!({
                "prefix": true, "suffix": index < 4, "before": "", "match": matched,
                "after": if index < 4 { "" } else { "!" },
            })
        );
    }
}

#[test]
fn traverses_bounded_windows_within_a_page_and_across_pages() {
    let dense = "valve ".repeat(560);
    let mut index = build_index(80, &[(1, &dense), (64, "valve later"), (80, "valve final")]);
    let mut query = options("valve");
    let first = search_index(&mut index, &query).unwrap();
    assert_eq!(first.results.len(), 500);
    assert!(first.truncated);
    query.result_offset = Some(500);
    let next = search_index(&mut index, &query).unwrap();
    assert_eq!(next.results.len(), 62);
    assert!(!next.truncated);
    assert_eq!(
        (
            next.results[0].match_index,
            next.results[0].page_match_index
        ),
        (500, 500)
    );
    assert_eq!(next.results.last().unwrap().page_number, 80);
    assert_eq!(next.coverage, first.coverage);
    query.result_offset = None;
    let last = search_index(&mut index, &query).unwrap();
    assert_eq!(last.results.len(), 500);
    assert_eq!(last.results[0].match_index, 62);
    assert_eq!(last.results.last().unwrap().match_index, 561);
    assert!(!last.truncated);
    assert_eq!(last.coverage, first.coverage);
    query.result_offset = Some(562);
    assert!(search_index(&mut index, &query).unwrap().results.is_empty());
}

#[test]
fn match_page_window_supports_offsets_and_tail_window() {
    let dense = "valve ".repeat(560);
    let first = match_page_window(&dense, "valve", false, false, false, 500, Some(0)).unwrap();
    assert_eq!(first.matches.len(), 500);
    assert!(first.truncated);
    assert_eq!(first.match_count, 501);

    let next = match_page_window(&dense, "valve", false, false, false, 500, Some(500)).unwrap();
    assert_eq!(next.matches.len(), 60);
    assert!(!next.truncated);
    assert_eq!(next.match_count, 560);
    assert_eq!(next.matches[0].page_match_index, 500);
    assert_eq!(next.matches.last().unwrap().page_match_index, 559);

    let tail = match_page_window(&dense, "valve", false, false, false, 500, None).unwrap();
    assert_eq!(tail.matches.len(), 500);
    assert!(!tail.truncated);
    assert_eq!(tail.match_count, 560);
    assert_eq!(tail.matches[0].page_match_index, 60);
    assert_eq!(tail.matches.last().unwrap().page_match_index, 559);
}

#[test]
fn stable_starters_take_the_quick_check_answer() {
    for character in (0..=0x10ffff).filter_map(char::from_u32) {
        if is_stable_starter(character) {
            assert_eq!(canonical_combining_class(character), 0, "{character:?}");
            assert_eq!(
                is_nfc_quick(std::iter::once(character)),
                IsNormalized::Yes,
                "{character:?}"
            );
            assert!(fold_search_ligature(character).is_none(), "{character:?}");
        }
    }
    let alphabet = [
        "a", "é", "e\u{301}", "\u{316}", "\u{301}", "\u{17f}", "\u{fb01}", "\u{2019}", "\u{2018}",
        "\u{5d0}", "\u{5b8}", "\u{fb2a}", "\u{627}", "\u{654}", "\u{ac00}", "\u{11a8}", "\u{1100}",
        "\u{1161}", "\u{304b}", "\u{3099}", "\u{4e00}", "\u{2126}", "\u{2000}", "\u{438}",
        "\u{306}", "\u{3a9}", "\u{344}", " ",
    ];
    for first in alphabet {
        for second in alphabet {
            for third in alphabet {
                let text = format!("{first}{second}{third}");
                let reference = is_nfc_quick(text.chars()) == IsNormalized::Yes
                    && text
                        .chars()
                        .all(|character| fold_search_ligature(character).is_none());
                assert_eq!(
                    is_search_normalized(&text, MarkScripts::NONE),
                    reference,
                    "{text:?}"
                );
            }
        }
    }
}

#[test]
fn mark_fold_fast_path_keeps_only_text_the_fold_leaves_unchanged() {
    let folds = [
        MarkScripts::HEBREW,
        MarkScripts::ARABIC,
        MarkScripts::SYRIAC,
        MarkScripts::GREEK,
        MarkScripts::ALL,
    ];
    for character in (0..=0x10ffff).filter_map(char::from_u32) {
        // Alone, and as a mark attached to a Greek letter.
        for text in [character.to_string(), format!("\u{3b1}{character}")] {
            for folds in folds {
                if is_search_normalized(&text, folds) {
                    assert_eq!(fold_search_marks(&text, folds), text, "{text:?} {folds:?}");
                }
            }
        }
    }
}

#[test]
fn query_marks_select_the_faithful_scripts() {
    let folded = |query: &str| search_mark_folds(&normalize_search_fragment(query));
    assert_eq!(folded("\u{5d4}\u{5d0}\u{5e8}\u{5e5}"), MarkScripts::ALL);
    assert_eq!(
        folded("\u{5d4}\u{5b8}"),
        MarkScripts(MarkScripts::ALL.0 & !MarkScripts::HEBREW.0)
    );
    // Maqaf is punctuation, not a point.
    assert_eq!(folded("\u{5db}\u{5dc}\u{5be}"), MarkScripts::ALL);
    // A presentation form decomposes to its letter and point.
    assert_eq!(
        folded("\u{fb2a}"),
        MarkScripts(MarkScripts::ALL.0 & !MarkScripts::HEBREW.0)
    );
    assert_eq!(
        folded("\u{643}\u{650}"),
        MarkScripts(MarkScripts::ALL.0 & !MarkScripts::ARABIC.0)
    );
    assert_eq!(
        folded("\u{71f}\u{733}"),
        MarkScripts(MarkScripts::ALL.0 & !MarkScripts::SYRIAC.0)
    );
    assert_eq!(
        folded("\u{1f00}"),
        MarkScripts(MarkScripts::ALL.0 & !MarkScripts::GREEK.0)
    );
    // Accents on Latin and Cyrillic letters are not Greek marks.
    assert_eq!(folded("caf\u{e9} \u{451}"), MarkScripts::ALL);
    assert_eq!(
        Matcher::new("\u{5d4}\u{5d0}\u{5e8}\u{5e5}", false, false, true)
            .unwrap()
            .mark_folds,
        MarkScripts::NONE
    );
}

#[test]
fn reads_page_text_in_chunks_across_their_boundaries() {
    let page = |padding: usize| format!("{}marker é", "x".repeat(padding));
    let texts = [
        page(0),
        page(READ_CHUNK_BYTES + 3),
        page(5),
        page(READ_CHUNK_BYTES - 40),
        page(READ_CHUNK_BYTES / 2),
        page(1),
    ];
    let pages: Vec<(u32, &str)> = (1..)
        .zip(&texts)
        .map(|(page_number, text)| (page_number, text.as_str()))
        .collect();
    let bytes = serialize_index(&build_index(7, &pages), REVISION).expect("serialize index");
    let mut loaded = load_index_bytes(&bytes, REVISION).unwrap().unwrap();
    let expected: Vec<_> = (1..)
        .zip(&texts)
        .map(|(page_number, text)| (page_number, text.len() - 9, text.len() - 3))
        .collect();
    assert_eq!(
        offsets(&search_index(&mut loaded, &options("marker")).unwrap()),
        expected
    );
    for filter in [vec![2, 6], vec![1, 4], vec![3, 5, 7]] {
        let mut query = options("marker");
        query.pages = Some(filter.iter().copied().collect());
        assert_eq!(
            offsets(&search_index(&mut loaded, &query).unwrap()),
            expected
                .iter()
                .copied()
                .filter(|(page_number, ..)| filter.contains(page_number))
                .collect::<Vec<_>>(),
            "pages {filter:?}"
        );
    }
    let excerpt = &search_index(&mut loaded, &options("é")).unwrap().results[1].excerpt;
    assert_eq!(
        (
            excerpt.prefix,
            excerpt.before.as_str(),
            excerpt.after.as_str()
        ),
        (true, format!("{}marker ", "x".repeat(17)).as_str(), "")
    );
}

#[test]
fn a_leading_space_query_crosses_long_blank_layout_runs() {
    let blank = " ".repeat(1024 * 1024);
    let text = format!("{blank}x needle");
    let mut index = build_index(1, &[(1, &text)]);
    assert_eq!(
        offsets(&search_index(&mut index, &options(" needle")).unwrap()),
        vec![(1, blank.len() + 1, blank.len() + 8)]
    );
}

#[test]
fn sparse_page_filter_does_not_read_unselected_intermediate_pages() {
    let skipped = format!("{}unselected", "y".repeat(16 * 1024));
    let raw = serialize_index(
        &build_index(
            3,
            &[(1, "alpha needle"), (2, &skipped), (3, "omega needle")],
        ),
        REVISION,
    )
    .expect("serialize index");
    let len = raw.len();
    let mut index = parse_index(
        SpyReader {
            inner: Cursor::new(raw),
            bytes_read: 0,
            read_calls: 0,
        },
        len,
        REVISION,
    )
    .expect("parse index")
    .expect("index not stale");

    index.data.bytes_read = 0;
    index.data.read_calls = 0;
    let mut query = options("needle");
    query.pages = Some([1, 3].into_iter().collect());
    assert_eq!(
        offsets(&search_index(&mut index, &query).unwrap()),
        vec![(1, 6, 12), (3, 6, 12)]
    );
    assert_eq!(index.data.read_calls, 4);
    assert!(index.data.bytes_read < 128);

    index.data.bytes_read = 0;
    index.data.read_calls = 0;
    let mut consecutive = options("needle");
    consecutive.pages = Some([2, 3].into_iter().collect());
    assert_eq!(
        offsets(&search_index(&mut index, &consecutive).unwrap()),
        vec![(3, 6, 12)]
    );
    assert_eq!(index.data.read_calls, 2);
}

#[test]
fn short_wasm_request_prefixes_are_invalid() {
    for prefix in [b"E".as_slice(), b"EPSR"] {
        let error = handle_wasm_request(prefix).expect_err("reject incomplete request prefix");
        assert_eq!(error.code, NativeErrorCode::InvalidRequest);
        assert!(error.message.contains("Truncated"));
    }
}

#[test]
fn wasm_match_page_admits_between_one_and_501_matches() {
    let request = |max_matches| {
        encode_request(
            &serde_json::json!({"op": "matchPage", "query": "x", "maxMatches": max_matches}),
            b"x",
        )
    };
    let result: serde_json::Value =
        serde_json::from_slice(&handle_wasm_request(&request(501)).unwrap()).unwrap();
    assert_eq!(
        result["matches"],
        serde_json::json!([{"pageMatchIndex": 0, "startOffset": 0, "endOffset": 1}])
    );

    for invalid_max in [0, 502] {
        let error =
            handle_wasm_request(&request(invalid_max)).expect_err("maxMatches out of range");
        assert_eq!(
            error.code,
            NativeErrorCode::TooLarge,
            "maxMatches {invalid_max}"
        );
    }
}

#[test]
fn wasm_search_admits_result_limit_and_context_independently() {
    let cache = serialize_index(&build_index(1, &[(1, "x")]), REVISION).unwrap();
    let request = |limit, context_chars| {
        encode_request(
            &serde_json::json!({
                "op": "search", "documentRevision": REVISION, "query": "x",
                "limit": limit, "contextChars": context_chars,
            }),
            &cache,
        )
    };
    let result: serde_json::Value =
        serde_json::from_slice(&handle_wasm_request(&request(500, 56)).unwrap()).unwrap();
    assert_eq!(result["results"].as_array().unwrap().len(), 1);

    for (limit, context_chars) in [(501, 24), (500, 57)] {
        let error =
            handle_wasm_request(&request(limit, context_chars)).expect_err("search bound exceeded");
        assert_eq!(
            error.code,
            NativeErrorCode::TooLarge,
            "limit {limit}, context {context_chars}"
        );
    }
}

#[test]
fn wasm_page_and_indexed_search_enforce_a_2048_utf16_unit_query_limit() {
    let cache = serialize_index(&build_index(1, &[(1, "x")]), REVISION).unwrap();
    let query_at_limit = "😀".repeat(1_024);
    let query_over_limit = format!("{query_at_limit}a");
    for (mut header, payload, result_key) in [
        (
            serde_json::json!({"op": "matchPage", "maxMatches": 1}),
            b"x".as_slice(),
            "matches",
        ),
        (
            serde_json::json!({"op": "search", "documentRevision": REVISION}),
            cache.as_slice(),
            "results",
        ),
    ] {
        header["query"] = serde_json::json!(query_at_limit);
        let result: serde_json::Value = serde_json::from_slice(
            &handle_wasm_request(&encode_request(&header, payload)).unwrap(),
        )
        .unwrap();
        assert_eq!(result[result_key], serde_json::json!([]));

        header["query"] = serde_json::json!(query_over_limit);
        let error = handle_wasm_request(&encode_request(&header, payload))
            .expect_err("query over 2048 UTF-16 units");
        assert_eq!(error.code, NativeErrorCode::TooLarge, "{}", header["op"]);
    }
}

#[test]
fn wasm_index_stat_and_search_enforce_an_8192_byte_revision_limit() {
    let revision_at_limit = "é".repeat(4_096);
    let revision_over_limit = format!("{revision_at_limit}a");
    let pages = encode_pages(&[(1, "x")]);
    let mut index_header =
        serde_json::json!({"op": "index", "documentRevision": revision_at_limit});
    let output = handle_wasm_request(&encode_request(&index_header, &pages)).unwrap();
    let coverage_len = u32::from_le_bytes(output[..4].try_into().unwrap()) as usize;
    let cache = &output[4 + coverage_len..];

    for (mut header, result_key) in [
        (
            serde_json::json!({"op": "stat", "documentRevision": revision_at_limit}),
            "pagesWritten",
        ),
        (
            serde_json::json!({"op": "search", "documentRevision": revision_at_limit, "query": "x"}),
            "results",
        ),
    ] {
        let result: serde_json::Value =
            serde_json::from_slice(&handle_wasm_request(&encode_request(&header, cache)).unwrap())
                .unwrap();
        assert!(result.get(result_key).is_some(), "{}", header["op"]);

        for invalid_revision in ["", &revision_over_limit] {
            header["documentRevision"] = serde_json::json!(invalid_revision);
            let error = handle_wasm_request(&encode_request(&header, cache))
                .expect_err("invalid revision length");
            assert_eq!(
                error.code,
                NativeErrorCode::InvalidRequest,
                "{}",
                header["op"]
            );
        }
    }
    for invalid_revision in ["", &revision_over_limit] {
        index_header["documentRevision"] = serde_json::json!(invalid_revision);
        let error = handle_wasm_request(&encode_request(&index_header, &pages))
            .expect_err("invalid revision length");
        assert_eq!(error.code, NativeErrorCode::InvalidRequest);
    }
}

#[test]
fn wasm_search_filters_pages_and_rejects_page_zero() {
    let cache = serialize_index(&build_index(2, &[(1, "x"), (2, "x")]), REVISION).unwrap();
    let request = |page| {
        encode_request(
            &serde_json::json!({"op": "search", "documentRevision": REVISION, "query": "x", "pages": [page]}),
            &cache,
        )
    };
    let result: serde_json::Value =
        serde_json::from_slice(&handle_wasm_request(&request(2)).unwrap()).unwrap();
    let hits = result["results"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["pageNumber"], 2);

    let error = handle_wasm_request(&request(0)).expect_err("pages must be 1-based");
    assert_eq!(error.code, NativeErrorCode::InvalidRequest);
}

#[test]
fn wasm_request_round_trips_index_stat_search_provisional_and_match_page() {
    let pages_payload = encode_pages(&[(1, "alpha needle"), (2, ""), (3, "omega needle")]);
    let index_req = encode_request(
        &serde_json::json!({
            "op": "index",
            "documentRevision": REVISION,
            "pageCount": 3,
        }),
        &pages_payload,
    );
    let index_out = handle_wasm_request(&index_req).expect("index op");
    let cov_len = u32::from_le_bytes(index_out[0..4].try_into().unwrap()) as usize;
    let coverage: serde_json::Value =
        serde_json::from_slice(&index_out[4..4 + cov_len]).expect("coverage json");
    assert_eq!(
        coverage,
        serde_json::json!({
            "pageCount": 3,
            "pagesScanned": 3,
            "pagesWritten": 2,
            "truncated": false,
            "missingTextPageSample": [2],
        })
    );
    let index_bytes = &index_out[4 + cov_len..];

    let stat_req = encode_request(
        &serde_json::json!({
            "op": "stat",
            "documentRevision": REVISION,
        }),
        index_bytes,
    );
    let stat_out: serde_json::Value =
        serde_json::from_slice(&handle_wasm_request(&stat_req).unwrap()).unwrap();
    assert_eq!(stat_out, coverage);

    let stale_stat_req = encode_request(
        &serde_json::json!({
            "op": "stat",
            "documentRevision": "other-rev",
        }),
        index_bytes,
    );
    let stale_out: serde_json::Value =
        serde_json::from_slice(&handle_wasm_request(&stale_stat_req).unwrap()).unwrap();
    assert_eq!(stale_out, serde_json::json!({ "stale": true }));

    let search_req = encode_request(
        &serde_json::json!({
            "op": "search",
            "documentRevision": REVISION,
            "query": "needle",
            "limit": 500,
            "contextChars": 24,
            "resultOffset": 0,
        }),
        index_bytes,
    );
    let search_out: serde_json::Value =
        serde_json::from_slice(&handle_wasm_request(&search_req).unwrap()).unwrap();
    assert_eq!(search_out["results"].as_array().unwrap().len(), 2);
    assert_eq!(search_out["truncated"], false);

    // Provisional search refuses regex when allowRegex is false.
    let provisional_regex = encode_request(
        &serde_json::json!({
            "op": "searchPages",
            "documentRevision": REVISION,
            "query": "[A-Z]+B|",
            "useRegex": true,
            "allowRegex": false,
        }),
        &pages_payload,
    );
    let err = handle_wasm_request(&provisional_regex).expect_err("refuse provisional regex");
    assert_eq!(err.code, NativeErrorCode::InvalidRequest);

    // MatchPage op
    let match_req = encode_request(
        &serde_json::json!({
            "op": "matchPage",
            "query": "needle",
            "maxMatches": 501,
            "resultOffset": "last",
        }),
        b"alpha needle beta needle",
    );
    let match_out: serde_json::Value =
        serde_json::from_slice(&handle_wasm_request(&match_req).unwrap()).unwrap();
    assert_eq!(match_out["matchCount"], 2);
    assert_eq!(match_out["truncated"], false);
    assert_eq!(match_out["matches"].as_array().unwrap().len(), 2);
}

#[test]
fn incomplete_pages_retain_verified_hits_and_coverage_across_all_index_paths() {
    use serde_json::{json, Value};

    // Enough room for "needle" three times. A later oversized or absent
    // record must not claim a partial extraction on a page we never admitted.
    let budget = TextBudget { page: 8, total: 18 };
    let verify =
        |pages: &[(u32, &str)], scanned: u32, incomplete: bool, hits: &[u32], absent: &[u32]| {
            let mut payload = Vec::new();
            for (i, &(flag, text)) in pages.iter().enumerate() {
                push_raw_page_record(&mut payload, i as u32 + 1, flag, text.as_bytes());
            }
            let count = pages.len() as u32;
            let index = read_binary_pages(&payload, Some(count), REVISION, budget).unwrap();
            let bytes = serialize_index(&index, REVISION).unwrap();
            let mut loaded = load_index_bytes(&bytes, REVISION).unwrap().unwrap();
            let expected = Coverage {
                page_count: count,
                pages_scanned: scanned,
                pages_written: hits.len() as u32,
                truncated: scanned < count,
                incomplete_text: incomplete,
                missing_text_page_sample: absent.to_vec(),
            };
            assert_eq!(loaded.coverage(), expected);
            let found = search_index(&mut loaded, &options("needle")).unwrap();
            assert_eq!(
                offsets(&found),
                hits.iter().map(|&page| (page, 0, 6)).collect::<Vec<_>>()
            );

            let run =
                |header, data: &[u8]| handle_wasm_request(&encode_request(&header, data)).unwrap();
            let json_op =
                |header, data: &[u8]| serde_json::from_slice::<Value>(&run(header, data)).unwrap();
            let mut request = json!({
                "op": "index", "documentRevision": REVISION, "pageCount": count,
                "maxPageTextBytes": budget.page, "maxTotalTextBytes": budget.total,
            });
            let built = run(request.clone(), &payload);
            let end = 4 + u32::from_le_bytes(built[..4].try_into().unwrap()) as usize;
            assert_eq!(&built[end..], &bytes);
            let coverage: Value = serde_json::from_slice(&built[4..end]).unwrap();
            assert_eq!(coverage, json!(expected));
            assert_eq!(
                coverage.get("incompleteText"),
                incomplete.then_some(&Value::Bool(true))
            );
            assert_eq!(
                json_op(json!({"op":"stat", "documentRevision":REVISION}), &bytes),
                coverage
            );
            let cached = json_op(
                json!({"op":"search","documentRevision":REVISION, "query":"needle"}),
                &bytes,
            );
            assert_eq!(cached["coverage"], coverage);
            request["op"] = json!("searchPages");
            request["query"] = json!("needle");
            assert_eq!(json_op(request, &payload), cached);
        };

    let hit = (PAGE_RECORD_FLAG_TEXT, "needle");
    let mixed = (PAGE_RECORD_FLAG_INCOMPLETE_TEXT, "needle");
    let missing = (PAGE_RECORD_FLAG_INCOMPLETE_TEXT, "");
    let oversized = (PAGE_RECORD_FLAG_INCOMPLETE_TEXT, "nine char");
    let over_budget = (PAGE_RECORD_FLAG_OVER_BUDGET, "");
    verify(&[missing], 1, true, &[], &[1]);
    verify(&[hit, mixed, missing, hit], 4, true, &[1, 2, 4], &[3]);
    verify(&[mixed, over_budget], 1, true, &[1], &[]);
    verify(&[hit, oversized, missing], 1, false, &[1], &[]);
    verify(&[hit, hit, hit, mixed], 3, false, &[1, 2, 3], &[]);
    verify(&[hit, hit, hit, hit, missing], 3, false, &[1, 2, 3], &[]);
    verify(&[mixed, hit, hit, hit], 3, true, &[1, 2, 3], &[]);
}

#[test]
fn greek_letter_ranges_match_the_greek_script_class() {
    let greek = Regex::new(r"\A\p{Script=Greek}\z").unwrap();
    let mismatches: Vec<_> = (0..=0x10ffff)
        .filter_map(char::from_u32)
        .filter(|&character| {
            let expected =
                character.is_alphabetic() && greek.is_match(character.encode_utf8(&mut [0; 4]));
            is_greek_letter(character) != expected
        })
        .map(|character| format!("{:04X}", u32::from(character)))
        .collect();
    assert!(mismatches.is_empty(), "{mismatches:?}");
}

/// The normalizer before the streaming rewrite, kept as the equivalence oracle.
fn fold_search_marks(value: &str, folds: MarkScripts) -> String {
    let mut base = None;
    let folded: String = value
        .nfd()
        .filter(|&character| {
            if !is_combining_mark(character) {
                base = Some(character);
                return true;
            }
            !(base.is_some()
                && search_mark_script(character, base).is_some_and(|script| folds.contains(script)))
        })
        .collect();
    folded.nfc().collect()
}

type TLegacySpans = Vec<(std::ops::Range<usize>, std::ops::Range<usize>)>;

fn legacy_normalized_text(value: &str, folds: MarkScripts) -> (String, TLegacySpans) {
    let mut text_out = String::with_capacity(value.len());
    let mut spans = Vec::new();
    static GROUPS: OnceLock<Regex> = OnceLock::new();
    let groups = GROUPS.get_or_init(|| {
        Regex::new(
            r"(?:[\u{1100}-\u{1112}][\u{1161}-\u{1175}][\u{11a8}-\u{11c2}]?|[\u{ac00}-\u{d7a3}][\u{11a8}-\u{11c2}]|\P{M})\p{M}*|\p{M}+",
        )
        .unwrap()
    });
    let bytes = value.as_bytes();
    let mut copied = 0;
    while let Some(first) = bytes[copied..].iter().position(|byte| !byte.is_ascii()) {
        let first = copied + first;
        let start = first.saturating_sub(1).max(copied);
        let end = bytes[first..]
            .iter()
            .position(u8::is_ascii)
            .map_or(bytes.len(), |offset| first + offset);
        if is_search_normalized(&value[start..end], folds) {
            text_out.push_str(&value[copied..end]);
            copied = end;
            continue;
        }
        text_out.push_str(&value[copied..start]);
        for group in groups.find_iter(&value[start..end]) {
            let original = group.as_str();
            if is_search_normalized(original, folds) {
                text_out.push_str(original);
                continue;
            }
            let mut text = normalize_search_fragment(original);
            if folds != MarkScripts::NONE {
                text = fold_search_marks(&text, folds);
            }
            let normalized_start = text_out.len();
            text_out.push_str(&text);
            if text != original {
                spans.push((
                    normalized_start..text_out.len(),
                    start + group.start()..start + group.end(),
                ));
            }
        }
        copied = end;
    }
    text_out.push_str(&value[copied..]);
    (text_out, spans)
}

const ALL_MARK_FOLDS: [MarkScripts; 16] = [
    MarkScripts(0),
    MarkScripts(1),
    MarkScripts(2),
    MarkScripts(3),
    MarkScripts(4),
    MarkScripts(5),
    MarkScripts(6),
    MarkScripts(7),
    MarkScripts(8),
    MarkScripts(9),
    MarkScripts(10),
    MarkScripts(11),
    MarkScripts(12),
    MarkScripts(13),
    MarkScripts(14),
    MarkScripts(15),
];

fn assert_normalizer_matches_legacy(text: &str, folds: MarkScripts, scratch: &mut String) {
    let (expected_text, expected_spans) = legacy_normalized_text(text, folds);
    let actual = NormalizedText::new(text, folds, scratch);
    assert_eq!(actual.text, expected_text, "{text:?} {folds:?}");
    assert_eq!(actual.spans, expected_spans, "{text:?} {folds:?}");
}

/// Vocalized and accented running text in the scripts whose marks fold,
/// as printed editions write them, plus scripts that only compose.
const MULTILINGUAL_SAMPLES: &[&str] = &[
    // Genesis 1:1-2 with points and cantillation, maqaf and sof pasuq.
    "בְּרֵאשִׁ֖ית בָּרָ֣א אֱלֹהִ֑ים אֵ֥ת הַשָּׁמַ֖יִם וְאֵ֥ת הָאָֽרֶץ׃ וְהָאָ֗רֶץ הָיְתָ֥ה תֹ֙הוּ֙ וָבֹ֔הוּ וְחֹ֖שֶׁךְ עַל־פְּנֵ֣י תְה֑וֹם",
    // Hebrew presentation forms with dagesh and shin dot, nun hafukha, paseq.
    "\u{fb2a}\u{fb2b}\u{fb2c}\u{fb35}\u{fb4b} ׆ ׀ \u{5c6} \u{5be}",
    // Al-Fatiha with harakat, shadda, superscript alef and hamza forms.
    "بِسْمِ ٱللَّهِ ٱلرَّحْمَٰنِ ٱلرَّحِيمِ ٱلْحَمْدُ لِلَّهِ رَبِّ ٱلْعَٰلَمِينَ أَإِآؤئ \u{627}\u{653}\u{627}\u{654}\u{648}\u{654}\u{6d5}\u{654}",
    // Arabic presentation forms and tatweel.
    "\u{fefb}\u{fef5}\u{fe8d}\u{fc5e}\u{fdf2} ـــ",
    // Peshitta John 1:1 with Eastern and Western vowels, qushshaya and rukkakha.
    "ܒ݁ܪܺܫܺܝܬ݂ ܐܺܝܬ݂ܰܘܗ݈ܝ ܗ݈ܘܳܐ ܡܶܠܬ݂ܳܐ ܘܗܽܘ ܡܶܠܬ݂ܳܐ ܐܺܝܬ݂ܰܘܗ݈ܝ ܗ݈ܘܳܐ ܠܘܳܬ݂ ܐܰܠܳܗܳܐ ܒܼܲܪܵܐ ܐܲܠܵܗܵܐ",
    // Polytonic Greek, precomposed and decomposed, with iota subscript and diaeresis.
    "Ἐν ἀρχῇ ἦν ὁ λόγος, καὶ ὁ λόγος ἦν πρὸς τὸν θεόν. Ἐ\u{301}ν α\u{313}\u{342}\u{345} ϊ\u{301} ΐ ῒ ᾯ ῼ \u{344} ΅ ῭ ῍",
    // Latin and Cyrillic with combining accents that never fold.
    "cafe\u{301} naïve Æsop ŉ ǅ ﬁnal ﬂour ﬀ ﬃ ﬄ ﬅ ﬆ ſtate ’tis ‘q ё й и\u{306} Ё",
    // Hangul syllables, conjoining jamo and compatibility jamo.
    "한국어 \u{1112}\u{1161}\u{11ab} \u{1100}\u{1173} \u{ac00}\u{11a8} \u{3131}\u{314f} \u{1100}\u{1161}\u{11a8}\u{302}",
    // Kana with combining voicing marks, Devanagari nukta, Tibetan vowels.
    "か\u{3099}ハ\u{309a} क\u{93c} \u{f71}\u{f72} \u{f73} \u{f40}\u{f75}",
    // Marks out of canonical order and orphan marks after ASCII and spaces.
    "a\u{301}\u{316} a\u{316}\u{301} \u{5b8}\u{5bc} x\u{5b8} \u{64e}\u{651}\u{301}\u{5b0} α\u{345}\u{301}\u{313}",
];

/// Scalars that exercise every branch of clustering, composition and
/// folding when strung together.
const NORMALIZER_ALPHABET: &[char] = &[
    'a',
    'e',
    'S',
    ' ',
    '-',
    '\u{5d0}',
    '\u{5e9}',
    '\u{5d1}',
    '\u{5b0}',
    '\u{5b8}',
    '\u{5bc}',
    '\u{5c1}',
    '\u{5c2}',
    '\u{591}',
    '\u{5a5}',
    '\u{5be}',
    '\u{5c0}',
    '\u{5c3}',
    '\u{5c6}',
    '\u{fb2a}',
    '\u{fb35}',
    '\u{627}',
    '\u{644}',
    '\u{648}',
    '\u{64a}',
    '\u{622}',
    '\u{623}',
    '\u{6c0}',
    '\u{64b}',
    '\u{64e}',
    '\u{651}',
    '\u{653}',
    '\u{654}',
    '\u{655}',
    '\u{670}',
    '\u{640}',
    '\u{fefb}',
    '\u{710}',
    '\u{712}',
    '\u{72c}',
    '\u{730}',
    '\u{733}',
    '\u{741}',
    '\u{742}',
    '\u{748}',
    '\u{74a}',
    '\u{3b1}',
    '\u{3bf}',
    '\u{3a9}',
    '\u{1f00}',
    '\u{1fb3}',
    '\u{390}',
    '\u{313}',
    '\u{314}',
    '\u{342}',
    '\u{345}',
    '\u{308}',
    '\u{301}',
    '\u{300}',
    '\u{316}',
    '\u{344}',
    '\u{385}',
    '\u{1fcd}',
    '\u{2126}',
    '\u{e9}',
    '\u{438}',
    '\u{306}',
    '\u{17f}',
    '\u{fb01}',
    '\u{fb03}',
    '\u{fb06}',
    '\u{2019}',
    '\u{2018}',
    '\u{1100}',
    '\u{1161}',
    '\u{11a8}',
    '\u{ac00}',
    '\u{d7a3}',
    '\u{304b}',
    '\u{3099}',
    '\u{915}',
    '\u{93c}',
    '\u{f71}',
    '\u{f72}',
    '\u{4e00}',
    '\u{20dd}',
    '\u{1d165}',
    '\u{1d16d}',
];

#[test]
fn streaming_normalizer_matches_the_legacy_regex_grouping_on_multilingual_text() {
    let mut scratch = String::new();
    let corpus: serde_json::Value = serde_json::from_str(include_str!(
        "../../../packages/contracts/searchConformanceCorpus.json"
    ))
    .unwrap();
    let corpus_texts = corpus["cases"].as_array().unwrap().iter().flat_map(|case| {
        [
            case["text"].as_str().unwrap(),
            case["query"].as_str().unwrap(),
        ]
    });
    for text in MULTILINGUAL_SAMPLES.iter().copied().chain(corpus_texts) {
        for folds in ALL_MARK_FOLDS {
            assert_normalizer_matches_legacy(text, folds, &mut scratch);
        }
    }
    // A page of mixed vocalized scripts, as one long text with ASCII runs.
    let page = MULTILINGUAL_SAMPLES.join(" line\n").repeat(4);
    for folds in ALL_MARK_FOLDS {
        assert_normalizer_matches_legacy(&page, folds, &mut scratch);
    }
}

#[test]
fn streaming_normalizer_matches_the_legacy_regex_grouping_on_generated_strings() {
    let mut scratch = String::new();
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut text = String::new();
    for _ in 0..20_000 {
        text.clear();
        let len = 1 + next() % 12;
        for _ in 0..len {
            text.push(NORMALIZER_ALPHABET[(next() % NORMALIZER_ALPHABET.len() as u64) as usize]);
        }
        let folds = ALL_MARK_FOLDS[(next() % 16) as usize];
        assert_normalizer_matches_legacy(&text, folds, &mut scratch);
    }
}

/// Marks newer than the regex crate's Unicode tables: the legacy grouping
/// split them from their base while the fold treated them as marks.
fn marks_unknown_to_the_regex_tables() -> Vec<char> {
    let mark = Regex::new(r"\A\p{M}\z").unwrap();
    (0..=0x10ffff)
        .filter_map(char::from_u32)
        .filter(|&character| {
            is_combining_mark(character) != mark.is_match(character.encode_utf8(&mut [0; 4]))
        })
        .collect()
}

#[test]
fn streaming_normalizer_matches_the_legacy_regex_grouping_for_every_scalar() {
    let mut scratch = String::new();
    let skewed = marks_unknown_to_the_regex_tables();
    for character in (0x80..=0x10ffff)
        .filter_map(char::from_u32)
        .filter(|character| !skewed.contains(character))
    {
        for text in [
            character.to_string(),
            format!("a{character}\u{301}"),
            format!("\u{3b1}{character}"),
            format!("\u{5d0}{character}\u{5b8}"),
        ] {
            for folds in [MarkScripts::NONE, MarkScripts::ALL] {
                assert_normalizer_matches_legacy(&text, folds, &mut scratch);
            }
        }
    }
}

#[test]
fn marks_newer_than_the_regex_tables_cluster_with_their_base() {
    // Unicode 17 marks: one mark table now decides both clustering and the
    // fold, so a mark on a Greek letter folds whatever its Unicode version.
    let skewed = marks_unknown_to_the_regex_tables();
    assert!(skewed.iter().all(|&character| is_combining_mark(character)));
    assert!(skewed.len() <= 42, "{skewed:?}");
    for character in skewed {
        let text = format!("\u{3b1}{character}");
        let normalized = NormalizedText::new(&text, MarkScripts::ALL, &mut String::new());
        assert_eq!(normalized.text, "\u{3b1}", "{character:?}");
        assert_eq!(normalized.spans, [(0..2, 0..text.len())]);
    }
}

fn serialized_index(revision: &str, pages: &[(u32, &str)]) -> Vec<u8> {
    let request = encode_request(
        &serde_json::json!({ "op": "index", "documentRevision": revision }),
        &encode_pages(pages),
    );
    let output = handle_wasm_request(&request).unwrap();
    let coverage_len = u32::from_le_bytes(output[0..4].try_into().unwrap()) as usize;
    output[4 + coverage_len..].to_vec()
}

fn wasm_search(revision: &str, index: &[u8], query: serde_json::Value) -> serde_json::Value {
    let mut header = serde_json::json!({ "op": "search", "documentRevision": revision });
    header
        .as_object_mut()
        .unwrap()
        .extend(query.as_object().unwrap().clone());
    serde_json::from_slice(&handle_wasm_request(&encode_request(&header, index)).unwrap()).unwrap()
}

fn uncached_search(revision: &str, index: &[u8], options: &SearchOptions) -> SearchResponse {
    search_index_borrowed(
        &load_index_bytes(index, revision).unwrap().unwrap(),
        options,
        None,
    )
    .unwrap()
}

const VOCALIZED_PAGES: &[(u32, &str)] = &[
    (1, "בְּרֵאשִׁית בָּרָא אֱלֹהִים אֵת הַשָּׁמַיִם"),
    (2, "plain ascii page with a needle"),
    (3, "بِسْمِ ٱللَّهِ ٱلرَّحْمَٰنِ ٱلرَّحِيمِ needle"),
    (4, "ܒ݁ܪܺܫܺܝܬ݂ ܐܺܝܬ݂ܰܘܗ݈ܝ ܗ݈ܘܳܐ ܡܶܠܬ݂ܳܐ"),
    (5, "Ἐν ἀρχῇ ἦν ὁ λόγος ﬁnal ſtate"),
];

#[test]
fn resident_page_folds_answer_repeated_queries_like_a_fresh_search() {
    let index = serialized_index(REVISION, VOCALIZED_PAGES);
    let mut resident = None;
    let queries = [
        ("ברא", false, false, false),
        ("בָּרָא", false, false, false),
        ("الرحمن", false, true, false),
        ("ܡܠܬܐ", false, false, false),
        ("λογος", false, false, false),
        ("Λόγος", true, false, false),
        ("final state", false, false, false),
        ("needle|ברא", false, false, true),
        ("missing", false, false, false),
    ];
    for _round in 0..2 {
        for (query, match_case, whole_word, use_regex) in queries {
            let mut search_options = options(query);
            search_options.match_case = match_case;
            search_options.whole_word = whole_word;
            search_options.use_regex = use_regex;
            let expected = uncached_search(REVISION, &index, &search_options);
            let actual = search_resident(
                &mut resident,
                &index,
                REVISION,
                &search_options,
                RESIDENT_INDEX_MAX_BYTES,
            )
            .unwrap()
            .unwrap();
            assert_eq!(actual, expected, "{query:?}");
        }
    }
    let folds = &resident.as_ref().unwrap().folds;
    // The literal queries without marks folded every page once; the ASCII
    // page needs no fold.
    assert!(folds.pages.iter().all(Option::is_some));
    assert!(folds.pages[1].as_ref().unwrap().is_none());
    assert!(folds.pages[0].as_ref().unwrap().is_some());
}

#[test]
fn a_replaced_index_is_never_answered_from_the_resident_folds() {
    let first = serialized_index(REVISION, &[(1, "שָׁלוֹם עוֹלָם"), (2, "other")]);
    // The same revision with different text, as a rebuilt index file holds.
    let rebuilt = serialized_index(REVISION, &[(1, "other"), (2, "שָׁלוֹם עוֹלָם")]);
    let next_revision = serialized_index("rev-2", &[(1, "nothing here")]);
    let pages = |response: serde_json::Value| {
        response["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|result| result["pageNumber"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    let query = || serde_json::json!({ "query": "שלום" });
    assert_eq!(pages(wasm_search(REVISION, &first, query())), [1]);
    assert_eq!(pages(wasm_search(REVISION, &first, query())), [1]);
    assert_eq!(pages(wasm_search(REVISION, &rebuilt, query())), [2]);
    assert_eq!(
        pages(wasm_search("rev-2", &next_revision, query())),
        Vec::<u64>::new()
    );
    assert_eq!(pages(wasm_search(REVISION, &first, query())), [1]);
    // A request for another revision of the resident bytes is stale.
    assert_eq!(
        wasm_search("rev-2", &first, query()),
        serde_json::json!({ "stale": true })
    );
    assert_eq!(pages(wasm_search(REVISION, &first, query())), [1]);
}

#[test]
fn resident_folds_stay_within_their_byte_budget() {
    let page = "בְּרֵאשִׁית בָּרָא אֱלֹהִים ".repeat(200);
    let pages: Vec<(u32, &str)> = (1..=8).map(|number| (number, page.as_str())).collect();
    let index = serialized_index(REVISION, &pages);
    let search_options = options("אלהים");
    let expected = uncached_search(REVISION, &index, &search_options);

    // An index larger than the budget is searched without a resident copy.
    let mut resident = None;
    let response = search_resident(
        &mut resident,
        &index,
        REVISION,
        &search_options,
        index.len(),
    )
    .unwrap();
    assert_eq!(response.unwrap(), expected);
    assert!(resident.is_none());

    // Room for the bytes and about three folded pages: the rest fold per search.
    let slot_bytes = pages.len() * std::mem::size_of::<Option<Option<NormalizedText>>>();
    let one_fold =
        NormalizedText::new(&page, MarkScripts::ALL, &mut String::new()).shrink_to_heap_bytes();
    let budget = index.len() + slot_bytes + one_fold * 3 + one_fold / 2;
    for _ in 0..2 {
        let response =
            search_resident(&mut resident, &index, REVISION, &search_options, budget).unwrap();
        assert_eq!(response.unwrap(), expected);
    }
    let folds = &resident.as_ref().unwrap().folds;
    assert_eq!(folds.pages.iter().filter(|page| page.is_some()).count(), 3);
    assert_eq!(folds.remaining_bytes, one_fold / 2);
}

#[test]
fn bloom_fold_char_is_sound_for_every_unicode_case_fold_in_regex() {
    let mut tested = 0usize;
    let mut mismatches = Vec::new();
    for scalar in 0u32..=0x10_ffff {
        let Some(character) = char::from_u32(scalar) else {
            continue;
        };
        let mut lower = character.to_lowercase();
        let lo = lower.next().unwrap_or(character);
        let single_lower = lower.next().is_none();
        if single_lower && lo != character {
            if bloom_fold_char(character) != bloom_fold_char(lo) {
                mismatches.push(format!(
                    "lower U+{scalar:04X} -> U+{:04X} ({:04X} != {:04X})",
                    lo as u32,
                    bloom_fold_char(character),
                    bloom_fold_char(lo)
                ));
            }
            tested += 1;
        }
        let mut upper = character.to_uppercase();
        let up = upper.next().unwrap_or(character);
        let single_upper = upper.next().is_none();
        if single_upper && up != character {
            let re = RegexBuilder::new(&format!("^{}$", regex::escape(&character.to_string())))
                .case_insensitive(true)
                .build()
                .unwrap();
            if re.is_match(&up.to_string()) && bloom_fold_char(character) != bloom_fold_char(up) {
                mismatches.push(format!(
                    "upper U+{scalar:04X} -> U+{:04X} ({:04X} != {:04X})",
                    up as u32,
                    bloom_fold_char(character),
                    bloom_fold_char(up)
                ));
            }
            tested += 1;
        }
    }
    assert!(
        mismatches.is_empty(),
        "bloom_fold_char mismatches ({}):\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
    assert!(tested > 2_000);
    // Explicitly check multi-way regex (?i) equivalence classes.
    for group in [
        &['s', 'S', '\u{017f}'][..],
        &['k', 'K', '\u{212a}'][..],
        &['\u{00e5}', '\u{00c5}', '\u{212b}'][..],
        &['\u{03c3}', '\u{03a3}', '\u{03c2}'][..],
        &['\u{03bc}', '\u{039c}', '\u{00b5}'][..],
        &['\u{03b2}', '\u{0392}', '\u{03d0}'][..],
        &['\u{03b8}', '\u{0398}', '\u{03d1}'][..],
        &['\u{03c6}', '\u{03a6}', '\u{03d5}'][..],
        &['\u{03c0}', '\u{03a0}', '\u{03d6}'][..],
        &['\u{03ba}', '\u{039a}', '\u{03f0}'][..],
        &['\u{03c1}', '\u{03a1}', '\u{03f1}'][..],
        &['\u{03b5}', '\u{0395}', '\u{03f5}'][..],
        &['\u{03b9}', '\u{0399}', '\u{1fbe}'][..],
        &['\u{03c9}', '\u{03a9}', '\u{2126}'][..],
        &['\u{00df}', '\u{1e9e}'][..],
    ] {
        let repr = bloom_fold_char(group[0]);
        for &ch in &group[1..] {
            assert_eq!(
                bloom_fold_char(ch),
                repr,
                "multi-way fold mismatch for U+{:04X}",
                ch as u32
            );
        }
    }
}

#[test]
fn bloom_keys_agree_across_every_case_class_but_iota() {
    let keys = |character: char| {
        let mut keys = Vec::new();
        emit_bloom_keys(character, &mut |key| keys.push(key));
        keys
    };
    let mut differing = BTreeSet::new();
    for character in (0u32..=0x10_ffff).filter_map(char::from_u32) {
        // Reordering moves only marks, so dropping them commutes with it.
        assert!(
            canonical_combining_class(character) == 0 || is_combining_mark(character),
            "U+{:04X}",
            character as u32
        );
        // Neither queries nor pages keep presentation ligatures.
        if fold_search_ligature(character).is_some() {
            continue;
        }
        let mut class =
            regex_syntax::hir::ClassUnicode::new([regex_syntax::hir::ClassUnicodeRange::new(
                character, character,
            )]);
        class.case_fold_simple();
        let own = keys(character);
        for member in class.iter().flat_map(|range| range.start()..=range.end()) {
            if keys(member) != own {
                differing.insert(character as u32);
            }
        }
    }
    assert_eq!(differing, BTreeSet::from([0x345, 0x399, 0x3b9, 0x1fbe]));
    assert!(differing
        .iter()
        .all(|&scalar| bloom_fold_char(char::from_u32(scalar).unwrap()) == 0x3b9));
}

#[test]
fn resident_bloom_and_deferred_last_match_uncached_across_scripts() {
    let index = serialized_index(REVISION, VOCALIZED_PAGES);
    let mut resident = None;
    let cases = [
        ("ברא", false, false, false, Some(0)),
        ("בָּרָא", false, false, false, Some(0)),
        ("בָּרָא", false, false, false, None),
        ("الرحمن", false, true, false, Some(0)),
        ("الرحمن", false, true, false, None),
        ("ܡܠܬܐ", false, false, false, Some(0)),
        ("λογος", false, false, false, Some(0)),
        ("Λόγος", true, false, false, Some(0)),
        ("final state", false, false, false, Some(0)),
        ("final", false, true, false, None),
        ("final\\s+state", false, false, true, Some(0)),
        ("(?i)final\\s+\\w+", false, false, true, Some(0)),
        ("needle|ברא", false, false, true, Some(0)),
        ("(?x) final ", false, false, true, Some(0)),
        ("finals?\\s+state", false, false, true, Some(0)),
        ("\\x66inal", false, false, true, Some(0)),
        ("\\u0066inal", false, false, true, Some(0)),
        ("[]f]inal", false, false, true, Some(0)),
        ("[^]x]inal", false, false, true, Some(0)),
        ("[a-z--[aeiou]]inal", false, false, true, Some(0)),
        ("finals{0,1}\\s+state", false, false, true, Some(0)),
        (r"abcd\{foo|needle", false, false, true, Some(0)),
        (" needle ", false, true, false, Some(0)),
    ];
    for _round in 0..3 {
        for (query, match_case, whole_word, use_regex, result_offset) in cases {
            let mut opts = options(query);
            opts.match_case = match_case;
            opts.whole_word = whole_word;
            opts.use_regex = use_regex;
            opts.result_offset = result_offset;
            opts.limit = 2;
            let expected = uncached_search(REVISION, &index, &opts);
            let actual = search_resident(
                &mut resident,
                &index,
                REVISION,
                &opts,
                RESIDENT_INDEX_MAX_BYTES,
            )
            .unwrap()
            .unwrap();
            assert_eq!(actual, expected, "{query:?} offset={result_offset:?}");
        }
    }
    assert!(resident.as_ref().unwrap().blooms.is_some());
}

#[test]
fn resident_search_preserves_composed_marks_word_edges_and_regex_matches() {
    let pages = [
        (
            1,
            "precomposed \u{fb1d}\u{05dc}\u{05d5}\u{05dd} and -- plus a  needle  b",
        ),
        (2, "literal abcd{foo or bar} and fo"),
        (3, "أول"),
    ];
    let index = serialized_index(REVISION, &pages);
    let mut resident = None;
    let cases = [
        (
            "\u{05d9}\u{05b4}\u{05dc}\u{05d5}\u{05dd}",
            false,
            false,
            false,
        ),
        ("\u{fb1d}\u{05dc}\u{05d5}\u{05dd}", false, false, false),
        ("أول", false, false, false),
        ("-", false, true, false),
        (" needle ", false, true, false),
        ("literal\\s+abcd{0,1}", false, false, true),
        (r"abcd\{foo|bar}", false, false, true),
        (r"\b{start}literal", false, false, true),
        (r"impossible[^^]|literal", false, false, true),
        (r"literalx{ 0 }", false, false, true),
    ];
    for _round in 0..2 {
        for (query, match_case, whole_word, use_regex) in cases {
            let mut opts = options(query);
            opts.match_case = match_case;
            opts.whole_word = whole_word;
            opts.use_regex = use_regex;
            let expected = uncached_search(REVISION, &index, &opts);
            let actual = search_resident(
                &mut resident,
                &index,
                REVISION,
                &opts,
                RESIDENT_INDEX_MAX_BYTES,
            )
            .unwrap()
            .unwrap();
            assert_eq!(actual, expected, "{query:?}");
            assert!(!actual.results.is_empty(), "expected match for {query:?}");
        }
    }
}

/// A deterministic xorshift generator, so a failing case reproduces from its seed.
struct Xorshift(u64);

impl Xorshift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

/// Letters whose case classes cross scripts or hold a mark, precomposed and
/// ligature forms, and the marks each fold drops or keeps; the iota, micro
/// and acute forms twice.
const MARK_HEAVY_ALPHABET: &[&str] = &[
    "a", "A", "k", "K", "s", "x", "\u{212a}", "\u{212b}", "\u{130}", "\u{131}", "\u{17f}",
    "\u{fb01}", "\u{3b1}", "\u{391}", "\u{3b9}", "\u{399}", "\u{3bb}", "\u{3bf}", "\u{3b3}",
    "\u{3bc}", "\u{39c}", "\u{b5}", "\u{3c3}", "\u{3c2}", "\u{3ac}", "\u{1fb3}", "\u{1f00}",
    "\u{e9}", "\u{5d1}", "\u{5e8}", "\u{5d0}", "\u{627}", "\u{644}", "\u{710}", "\u{301}",
    "\u{308}", "\u{313}", "\u{323}", "\u{342}", "\u{345}", "\u{5b8}", "\u{5bc}", "\u{591}",
    "\u{592}", "\u{64e}", "\u{651}", "\u{654}", "\u{730}", " ", "\u{a0}", "\u{3b9}", "\u{345}",
    "\u{b5}", "\u{301}",
];

fn generated_text(random: &mut Xorshift, max_len: usize) -> String {
    let len = 1 + random.below(max_len);
    (0..len).map(|_| random.pick(MARK_HEAVY_ALPHABET)).collect()
}

/// A query a page may answer: a slice of the page, recased, renormalized or
/// with a mark added, or fresh text.
fn generated_query(random: &mut Xorshift, pages: &[String]) -> String {
    let page: Vec<char> = pages[random.below(pages.len())].chars().collect();
    let start = random.below(page.len());
    let end = (start + 1 + random.below(6)).min(page.len());
    let slice: String = page[start..end].iter().collect();
    match random.below(6) {
        0 => slice
            .chars()
            .map(|character| {
                // Any member of the simple case class the regex matches.
                let mut class = regex_syntax::hir::ClassUnicode::new([
                    regex_syntax::hir::ClassUnicodeRange::new(character, character),
                ]);
                class.case_fold_simple();
                let members: Vec<char> = class
                    .iter()
                    .flat_map(|range| range.start()..=range.end())
                    .collect();
                members[random.below(members.len())]
            })
            .collect(),
        1 => slice.nfd().collect(),
        2 => slice + random.pick(MARK_HEAVY_ALPHABET),
        3 => generated_text(random, 5),
        _ => slice,
    }
}

/// A regex over `query`: as written, grouped, behind an alternative that
/// never matches, or after a class only case-insensitive matching fills.
fn generated_regex(random: &mut Xorshift, query: &str) -> String {
    let escaped = regex::escape(query);
    let first = query.chars().next().unwrap_or('a');
    let rest = regex::escape(&query[first.len_utf8()..]);
    let upper: String = first.to_uppercase().collect();
    match random.below(6) {
        0 => format!("(?:{escaped})"),
        1 => format!("zqzq|{escaped}"),
        2 => format!(
            "[{}&&{}]{rest}|zqzq",
            regex::escape(&first.to_string()),
            regex::escape(&upper)
        ),
        3 => format!("{escaped}.?"),
        _ => escaped,
    }
}

#[test]
fn resident_search_answers_generated_mark_heavy_queries_like_a_fresh_search() {
    let mut random = Xorshift(0x9e37_79b9_7f4a_7c15);
    for document in 0..96 {
        let pages: Vec<String> = (0..4).map(|_| generated_text(&mut random, 12)).collect();
        let numbered: Vec<(u32, &str)> = (1..).zip(pages.iter().map(String::as_str)).collect();
        let index = serialized_index(REVISION, &numbered);
        let mut resident = None;
        for _ in 0..30 {
            let query = generated_query(&mut random, &pages);
            if query.trim().is_empty() {
                continue;
            }
            let mut opts = options(&query);
            opts.match_case = random.below(3) == 0;
            opts.whole_word = random.below(8) == 0;
            opts.use_regex = random.below(2) == 0;
            if opts.use_regex {
                opts.query = generated_regex(&mut random, &query);
            }
            let expected = uncached_search(REVISION, &index, &opts);
            for round in 1..=2 {
                let actual = search_resident(
                    &mut resident,
                    &index,
                    REVISION,
                    &opts,
                    RESIDENT_INDEX_MAX_BYTES,
                )
                .unwrap()
                .unwrap();
                assert_eq!(
                    offsets(&actual),
                    offsets(&expected),
                    "document {document} round {round} pages {pages:?} query {:?} \
                     case {} word {} regex {}",
                    opts.query,
                    opts.match_case,
                    opts.whole_word,
                    opts.use_regex,
                );
            }
        }
    }
}

#[test]
fn fast_tables_and_predicates_match_reference_over_all_unicode_scalars() {
    let word_re = Regex::new(&format!("^[{WORD_CHARACTER_CLASS}]$")).unwrap();
    let mut buf = [0u8; 4];
    for character in (0..=0x10ffff).filter_map(char::from_u32) {
        let s = character.encode_utf8(&mut buf);
        assert_eq!(
            is_combining_mark_fast(character),
            is_combining_mark(character),
            "combining mark mismatch for {character:?}"
        );
        assert_eq!(
            is_word_character(character),
            word_re.is_match(s),
            "word character mismatch for {character:?}"
        );
        assert_eq!(
            utf16_len(s),
            s.encode_utf16().count(),
            "utf16_len mismatch for {character:?}"
        );
    }
}

#[test]
fn fast_page_bloom_and_meta_match_reference_on_multilingual_corpus() {
    let reference_bloom = |text: &str| {
        let mut bits = Box::new([0u64; BLOOM_WORDS]);
        let mut run = TrigramRun::default();
        for character in text.chars() {
            emit_bloom_keys(character, &mut |key| run.push(key, &mut bits));
        }
        bits
    };
    let reference_meta = |text: &str| {
        if text.is_ascii() {
            return PAGE_META_INIT;
        }
        let mut flags = PAGE_META_INIT | (MarkScripts::ALL.0 & !search_mark_folds(text).0);
        if needs_normalization(text, MarkScripts::NONE) {
            flags |= PAGE_META_NEEDS_BASE_NORM;
        }
        flags
    };
    let samples = [
        "Plain ASCII text with\ttabs\nand\r\nnewlines.",
        "بِسْمِ اللَّهِ الرَّحْمَٰنِ أَحْمَدُ ؤ إ ئ ۀ ۂ ۓ",
        "בְּרֵאשִׁית בָּרָא אֱלֹהִים \u{fb2a}",
        "ܒ݁ܪܺܫܺܝܬ݂ ܐܺܝܬ݂ܰܘܗ݈ܝ \u{711} ܡܶܠܬ݂ܳܐ",
        "Ἐν ἀρχῇ ἦν ὁ λό\u{0301}γος, καὶ ὁ λόγος ῍ Ω",
        "ﬁnal ſtate Kelvin İstanbul ıslak café ёлка",
        "a\u{711}\u{301} α\u{711} 한글 \u{1100}\u{1161}\u{11a8} 😀🌍",
    ];
    for sample in samples {
        assert_eq!(
            build_page_bloom(sample),
            reference_bloom(sample),
            "bloom mismatch for {sample:?}"
        );
        assert_eq!(
            scan_page_meta(sample),
            reference_meta(sample),
            "meta mismatch for {sample:?}"
        );
    }
}

#[test]
fn fast_literal_matchers_preserve_unicode_case_edge_cases() {
    // Turkish dotted/dotless I, Kelvin sign, long s, overlapping whole-word boundaries,
    // and caseless Semitic queries must match the general regex path identically.
    let pages = [
        (1, "İstanbul ıslak I i Kelvin Kelvin kelvin ſtate state"),
        (2, "αβγδεζηθικλμνξοπρστυφχψω Σ σ ς λόγος"),
        (3, "אֱלֹהִים אלהים בְּיִשְׂרָאֵל"),
        (4, "بِسْمِ اللَّهِ الرَّحْمَٰنِ manuscripts MANUSCRIPTS MaNuScRiPtS"),
    ];
    let index = serialized_index(REVISION, &pages);
    let queries = [
        ("i", false, false),
        ("i", true, false),
        ("istanbul", false, true),
        ("islak", false, true),
        ("kelvin", false, true),
        ("state", false, true),
        ("manuscripts", false, true),
        ("manuscripts", true, false),
        ("אלהים", false, true),
        ("الله", false, true),
        ("λογος", false, true),
        ("ς", false, false),
        ("s", false, false),
    ];
    for (query, match_case, whole_word) in queries {
        let mut opts = options(query);
        opts.match_case = match_case;
        opts.whole_word = whole_word;
        let expected = {
            let escaped = regex::escape(&normalize_search_fragment(query));
            let re = RegexBuilder::new(&escaped)
                .case_insensitive(!match_case)
                .build()
                .unwrap();
            let mut count = 0usize;
            for &(_, text) in &pages {
                let norm = NormalizedText::new(text, search_mark_folds(query), &mut String::new());
                for m in re.find_iter(&norm.text) {
                    if whole_word {
                        let prev = norm.text[..m.start()]
                            .chars()
                            .next_back()
                            .is_some_and(is_word_character);
                        let next = norm.text[m.end()..]
                            .chars()
                            .next()
                            .is_some_and(is_word_character);
                        if prev || next {
                            continue;
                        }
                    }
                    count += 1;
                }
            }
            count
        };
        let actual = uncached_search(REVISION, &index, &opts);
        assert_eq!(
            actual.results.len(),
            expected,
            "query={query:?} match_case={match_case} whole_word={whole_word}"
        );
    }
}

/// A hyphen at a line's end belongs to the word or only broke it. Both spellings
/// find the word and mark the same place; elsewhere a hyphen stays a hyphen.
#[test]
fn a_word_broken_at_a_line_end_is_found_with_and_without_its_hyphen() {
    let pages = [
        (1, "COVID\u{ad}19 exam\u{ad}ple, \u{fb01}n\u{ad}\u{fb01}n"),
        (2, "COVID19 resign example"),
        (3, "COVID-19 vacci\u{ad}nation state\u{ad}of-the-art"),
    ];
    let index = serialized_index(REVISION, &pages);
    let spans = |query: &str, whole_word: bool, use_regex: bool| {
        let options = SearchOptions {
            whole_word,
            use_regex,
            ..options(query)
        };
        let found: Vec<_> = uncached_search(REVISION, &index, &options)
            .results
            .into_iter()
            .map(|hit| (hit.page_number, hit.start_offset, hit.end_offset))
            .collect();
        // The first search reads the pages, the second its filters and folds.
        for _ in 0..2 {
            let cached = wasm_search(
                REVISION,
                &index,
                serde_json::json!({"query": query, "wholeWord": whole_word, "useRegex": use_regex,
                    "limit": MAX_RESULT_LIMIT, "contextChars": 24, "resultOffset": 0}),
            );
            let cached: Vec<_> = cached["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|hit| {
                    let number = |key: &str| hit[key].as_u64().unwrap();
                    let page = number("pageNumber") as u32;
                    let start = number("startOffset") as usize;
                    (page, start, number("endOffset") as usize)
                })
                .collect();
            assert_eq!(cached, found, "{query}");
        }
        found
    };
    for whole_word in [false, true] {
        let find = |query: &str| spans(query, whole_word, false);
        assert_eq!(find("covid-19"), [(1, 0, 8), (3, 0, 8)]);
        assert_eq!(find("covid19"), [(1, 0, 8), (2, 0, 7)]);
        assert_eq!(find("example"), [(1, 9, 17), (2, 15, 22)]);
        assert_eq!(find("exam-ple"), [(1, 9, 17)]);
        assert_eq!(find("fin-fin"), [(1, 19, 24)]);
        assert_eq!(find("re-sign"), []);
        assert_eq!(find("covid-19 vaccination"), [(3, 0, 21)]);
        assert_eq!(find("state-of-the-art"), [(3, 22, 38)]);
    }
    assert_eq!(spans("covid-", false, false), [(1, 0, 5), (3, 0, 6)]);
    assert_eq!(spans("19", false, false)[0], (1, 6, 8));
    assert_eq!(spans(r"exam\w+", false, true), [(1, 9, 17), (2, 15, 22)]);
}

#[test]
fn literal_markup_occurrences_keep_their_page_ordinals_and_source_ranges() {
    for (text, query, whole, expected) in [
        ("e\u{ad}mail e-mail", "e-mail", false, vec![(0, 6), (7, 13)]),
        ("oﬃce office", "office", true, vec![(0, 4), (5, 11)]),
        ("aaa", "aa", false, vec![(0, 2)]),
        ("foo_bar foo", "foo", true, vec![(8, 11)]),
        ("art’s art", "art", true, vec![(6, 9)]),
        ("art's art", "art", true, vec![(6, 9)]),
        ("e\u{301}a e", "e", true, vec![(4, 5)]),
        ("日本語", "本", true, vec![(1, 2)]),
        ("στην οδός Αθηνάς", "ΟΔΌΣ", true, vec![(5, 9)]),
        ("İstanbul beta", "i", false, vec![]),
        ("İstanbul beta", "İSTANBUL", false, vec![(0, 8)]),
        ("𝒜lpha beta", "beta", false, vec![(7, 11)]),
    ] {
        let result = match_page_window(text, query, false, whole, false, 20, Some(0)).unwrap();
        assert_eq!(result.matches.len(), expected.len(), "{text}");
        for (i, (hit, range)) in result.matches.iter().zip(expected).enumerate() {
            assert_eq!(hit.page_match_index, i);
            assert_eq!((hit.start_offset, hit.end_offset), range, "{text}");
        }
    }
}

#[test]
fn printed_arabic_forms_match_in_both_directions_with_original_spans() {
    let mut index = build_index(1, &[(1, "😀 بﻻد بلاد ①")]);
    for query in ["بلاد", "بﻻد"] {
        let hits = search_index(&mut index, &options(query)).unwrap().results;
        assert_eq!(hits.len(), 2);
        assert_eq!((hits[0].start_offset, hits[0].end_offset), (3, 6));
        assert_eq!(hits[0].excerpt.matched_text, "بﻻد");
    }
    let hits = search_index(&mut index, &options("ل")).unwrap().results;
    assert_eq!((hits[0].start_offset, hits[0].end_offset), (4, 5));
    assert!(search_index(&mut index, &options("1"))
        .unwrap()
        .results
        .is_empty());
}

#[test]
fn a_decomposed_accent_in_a_regex_finds_composed_text() {
    let mut index = build_index(1, &[(1, "Café naïve")]);
    let mut request = options("cafe\u{301}\\s+nai\u{308}ve");
    request.use_regex = true;
    let hits = search_index(&mut index, &request).unwrap().results;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].excerpt.matched_text, "Café naïve");
}

#[test]
fn printed_regex_syntax_is_never_ligature_folded() {
    let mut index = build_index(1, &[(1, "f i fi ﬁ")]);
    for query in ["[ﬁ]", "ﬁ+"] {
        let mut request = options(query);
        request.use_regex = true;
        assert!(search_index(&mut index, &request)
            .unwrap()
            .results
            .is_empty());
    }
}
