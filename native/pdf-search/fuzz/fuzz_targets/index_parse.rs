#![no_main]

use evb_pdf_search::{load_index_bytes, search_index, SearchOptions};
use libfuzzer_sys::fuzz_target;

const FUZZ_REVISION: &str = "fuzz-rev";
const MAX_FUZZ_INPUT_BYTES: usize = 64 * 1024;

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_FUZZ_INPUT_BYTES {
        return;
    }
    if let Ok(Some(mut index)) = load_index_bytes(data, FUZZ_REVISION) {
        let _ = index.coverage();
        let options = SearchOptions {
            query: "a".to_string(),
            limit: 8,
            context_chars: 8,
            result_offset: Some(0),
            match_case: false,
            whole_word: false,
            use_regex: false,
            pages: None,
        };
        let _ = search_index(&mut index, &options);
    }
    let _ = load_index_bytes(data, "");
});
