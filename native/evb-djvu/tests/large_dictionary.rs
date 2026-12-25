//! A shared symbol dictionary with more symbols than the former 65,536 record limit.
use djvu_rs::{
    jb2::{
        decode, decode_dict,
        encode::{encode_jb2_dict_with_shared, encode_jb2_djbz},
    },
    Bitmap,
};

#[test]
fn a_page_finds_the_last_symbol_of_a_70_000_symbol_dictionary() {
    let mut dot = Bitmap::new(1, 1);
    dot.set(0, 0, true);
    // A shape no other symbol has, so the page can only take it from the end.
    let mut corner = Bitmap::new(5, 5);
    let mut page = Bitmap::new(40, 40);
    for at in 0..5 {
        for (x, y) in [(0, at), (at, 4)] {
            corner.set(x, y, true);
            page.set(x + 10, y + 20, true);
        }
    }
    let mut symbols = vec![dot; 69_999];
    symbols.push(corner);

    let stream = encode_jb2_dict_with_shared(&page, &symbols);
    assert!(
        decode(&stream, None).is_err(),
        "the page must need the dictionary"
    );
    let dictionary = decode_dict(&encode_jb2_djbz(&symbols), None).unwrap();
    assert_eq!(decode(&stream, Some(&dictionary)).unwrap().data, page.data);
}
