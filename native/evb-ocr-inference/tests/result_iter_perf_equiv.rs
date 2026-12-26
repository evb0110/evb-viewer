use evb_ocr_inference::result::iter::{Level, ResultIter};
use evb_ocr_inference::result::{BBox, Block, Page, Paragraph, SymbolResult, TextLine, WordResult};

fn make_word(text: &str, left: i32, top: i32, blanks: i32) -> WordResult {
    // Tesseract stores each word's symbols geometrically left-to-right, so RTL
    // words have their symbols in reversed visual order before bidi reordering.
    let is_rtl = text.chars().any(|c| ('\u{0590}'..='\u{05FF}').contains(&c));
    let visual_chars: Vec<char> = if is_rtl {
        text.chars().rev().collect()
    } else {
        text.chars().collect()
    };
    let mut symbols = Vec::new();
    let mut x = left;
    for ch in visual_chars {
        symbols.push(SymbolResult {
            text: ch.to_string(),
            bbox: BBox {
                left: x,
                top,
                right: x + 10,
                bottom: top + 16,
            },
            ..SymbolResult::default()
        });
        x += 10;
    }
    WordResult {
        text: text.to_string(),
        bbox: BBox {
            left,
            top,
            right: x.max(left + 1),
            bottom: top + 16,
        },
        symbols,
        blanks_before: blanks,
        ..WordResult::default()
    }
}

#[test]
fn result_iter_bidi_ltr_rtl_mixed_and_empty_blocks_preserve_exact_semantics() {
    let page = Page {
        width: 1200,
        height: 1600,
        blocks: vec![
            // Leading empty block (image block)
            Block::default(),
            // Mixed LTR paragraph with embedded RTL words and multiple lines
            Block {
                paragraphs: vec![
                    Paragraph {
                        lines: vec![
                            TextLine {
                                words: vec![
                                    make_word("Hello", 10, 10, 0),
                                    make_word("שלום", 80, 10, 1),
                                    make_word("עולם", 140, 10, 1),
                                    make_word("world", 200, 10, 2),
                                ],
                                ..TextLine::default()
                            },
                            TextLine {
                                words: vec![
                                    make_word("Second", 10, 40, 0),
                                    make_word("line", 90, 40, 1),
                                ],
                                ..TextLine::default()
                            },
                        ],
                        ..Paragraph::default()
                    },
                    // Pure RTL paragraph with embedded LTR and numbers
                    Paragraph {
                        lines: vec![
                            TextLine {
                                words: vec![
                                    make_word("אחד", 10, 90, 0),
                                    make_word("123", 60, 90, 1),
                                    make_word("abc", 110, 90, 1),
                                    make_word("שתיים", 160, 90, 1),
                                ],
                                ..TextLine::default()
                            },
                            TextLine {
                                words: vec![
                                    make_word("שלוש", 10, 120, 0),
                                    make_word("ארבע", 80, 120, 1),
                                ],
                                ..TextLine::default()
                            },
                        ],
                        ..Paragraph::default()
                    },
                ],
                ..Block::default()
            },
            // Middle empty block
            Block::default(),
            // Trailing LTR block
            Block {
                paragraphs: vec![Paragraph {
                    lines: vec![TextLine {
                        words: vec![make_word("Tail", 10, 200, 0)],
                        ..TextLine::default()
                    }],
                    ..Paragraph::default()
                }],
                ..Block::default()
            },
        ],
        ..Page::default()
    };

    let mut it = ResultIter::new(&page);
    let mut visited = Vec::new();
    loop {
        if let Some(w) = it.word() {
            visited.push((
                w.text.clone(),
                it.paragraph_is_ltr(),
                it.blanks_before_word(),
                it.is_at_beginning_of(Level::Block),
                it.is_at_beginning_of(Level::Para),
                it.is_at_beginning_of(Level::TextLine),
                it.utf8_text(Level::Word),
            ));
        }
        if !it.next(Level::Word) {
            break;
        }
    }
    // Check EOF blanks_before_word after RTL/LTR page remains 1 (Tesseract semantics).
    assert_eq!(it.blanks_before_word(), 1);

    // Expected reading order:
    // Para 1 (LTR): Hello, עולם, שלום, world, Second, line
    // Para 2 (RTL): שתיים, abc, 123, אחד, ארבע, שלוש
    // Block 3 (LTR): Tail
    let texts: Vec<&str> = visited.iter().map(|v| v.0.as_str()).collect();
    assert_eq!(
        texts,
        vec![
            "Hello",
            "עולם",
            "שלום",
            "world",
            "Second",
            "line",
            "שתיים",
            "abc",
            "123",
            "אחד",
            "ארבע",
            "שלוש",
            "Tail",
        ]
    );
    // Paragraph directions
    assert!(visited[0].1); // Hello -> LTR
    assert!(!visited[6].1); // שתיים -> RTL
    assert!(visited[12].1); // Tail -> LTR
    // Blanks before word: RTL line start = 0, subsequent = 1
    assert_eq!(visited[0].2, 0);
    assert_eq!(visited[3].2, 2); // LTR preserves blanks_before
    assert_eq!(visited[6].2, 0); // RTL first logical word on line
    assert_eq!(visited[7].2, 1); // RTL subsequent word on line
    assert_eq!(visited[10].2, 0); // RTL second line start
    assert_eq!(visited[11].2, 1);

    // Verify restart_paragraph and restart_row return to exact paragraph/row start
    let mut it2 = ResultIter::new(&page);
    while it2.word().map(|w| w.text.as_str()) != Some("line") {
        assert!(it2.next(Level::Word));
    }
    it2.restart_row();
    assert_eq!(it2.word().map(|w| w.text.as_str()), Some("Second"));
    it2.restart_paragraph();
    assert_eq!(it2.word().map(|w| w.text.as_str()), Some("Hello"));
    // Full block utf8_text matches non-empty output
    assert!(it2.utf8_text(Level::Block).unwrap().contains("Hello"));
    assert!(it2.utf8_text(Level::Block).unwrap().contains("שתיים"));
}
