use evb_ocr::{read_lexicon, read_word_list};

#[test]
fn small_dictionary_is_available_to_early_print_only() {
    let model = include_bytes!(
        "../../../tests/fixtures/electron/early-print/eight-latin-words.traineddata"
    );
    let mut words = read_word_list(model).unwrap();
    words.sort();
    assert_eq!(
        words,
        ["Domini", "Dominica", "Octava", "Octavam", "Paschae", "eodem", "festo", "à"]
    );
    assert!(read_lexicon(model).is_none());
}
