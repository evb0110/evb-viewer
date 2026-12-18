use evb_ocr_inference::{
    dict::{DawgType, SquishedDawg, SYSTEM_DAWG_PERM},
    model::{split_traineddata, Unicharset, TESSDATA_LSTM_UNICHARSET},
};
use std::collections::HashSet;

const LSTM_SYSTEM_DAWG: usize = 19;

/// Exact spellings in dictionary order, including small early-print dictionaries.
pub fn read_word_list(data: &[u8]) -> Option<Vec<String>> {
    read_dictionary(data, false)
}

/// Tiny dictionaries offer no reliable evidence for multilingual fusion.
pub fn read_lexicon(data: &[u8]) -> Option<HashSet<String>> {
    read_dictionary(data, true)
}

fn read_dictionary<T: Default + Extend<String>>(data: &[u8], fusion: bool) -> Option<T> {
    if data.len() > 256 * 1024 * 1024 {
        return None;
    }
    let parts = split_traineddata(data).ok()?;
    let bytes = parts[LSTM_SYSTEM_DAWG]?;
    if fusion && bytes.len() > 16 * 1024 * 1024 {
        return None;
    }
    let graph = SquishedDawg::load(bytes, DawgType::Word, SYSTEM_DAWG_PERM).ok()?;
    if fusion && graph.edge_count() < 5_000 {
        return None;
    }
    let chars =
        Unicharset::parse(std::str::from_utf8(parts[TESSDATA_LSTM_UNICHARSET]?).ok()?).ok()?;
    let mut words = T::default();
    graph.visit_words(&chars, |word| words.extend([word.to_owned()]))?;
    Some(words)
}
