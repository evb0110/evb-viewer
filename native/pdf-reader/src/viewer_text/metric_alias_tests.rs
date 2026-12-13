use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{
    extract_page_content, Decline, Limits, PdfTextContent, TextOptions, MAX_DIFFERENCES_LEN,
    MAX_REF_DEPTH,
};
use crate::pdf_source::{ByteSource, SourcePdf};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
use serde_json::Value;

const LATIN_PROBE: &[u8] = b"WA'i\x80\xE9";
const SHORT_PROBE: &[u8] = b"WA'i";
const SYMBOL_PROBE: &[u8] = b"ABab";
const LATIN_TEXT: &str = "WA'i\u{20AC}\u{00E9}";
const SYMBOL_TEXT: &str = "\u{0391}\u{0392}\u{03B1}\u{03B2}";
const DINGBATS_TEXT: &str = "\u{2721}\u{2722}\u{2741}\u{2742}";
const OP54_QUERY: &[u8] =
    br#"{"kind":"text","pageNumber":1,"options":{"disableNormalization":true}}"#;
const FD_ID: ObjectId = (50, 0);
const EXTRA_ID: ObjectId = (51, 0);
const DIFF_ID: ObjectId = (52, 0);
const CMAP_ID: ObjectId = (53, 0);

struct AliasGroup {
    names: &'static str,
    enc: Option<&'static str>,
    probe: &'static [u8],
    text: &'static str,
    width: f64,
}

impl AliasGroup {
    const fn latin(names: &'static str, width: f64) -> Self {
        Self {
            names,
            enc: Some("WinAnsiEncoding"),
            probe: LATIN_PROBE,
            text: LATIN_TEXT,
            width,
        }
    }
    const fn symbol(names: &'static str, width: f64) -> Self {
        Self {
            names,
            enc: None,
            probe: SYMBOL_PROBE,
            text: SYMBOL_TEXT,
            width,
        }
    }
}

struct FontSpec {
    dict: Dictionary,
    extra: Vec<(ObjectId, Object)>,
}

impl FontSpec {
    fn new(subtype: &str, base: &str) -> Self {
        let mut dict = dictionary! { "Type" => "Font", "Subtype" => subtype };
        if !base.is_empty() {
            dict.set("BaseFont", base);
        }
        Self {
            dict,
            extra: Vec::new(),
        }
    }
    fn set(mut self, k: &str, v: impl Into<Object>) -> Self {
        self.dict.set(k, v);
        self
    }
    fn enc(self, name: &str) -> Self {
        self.set("Encoding", name)
    }
    fn fd(mut self, name: &str, flags: i64, extra: &[(&str, Object)]) -> Self {
        let mut d =
            dictionary! { "Type" => "FontDescriptor", "FontName" => name, "Flags" => flags };
        for (k, v) in extra {
            d.set(*k, v.clone());
        }
        self.extra.push((FD_ID, Object::Dictionary(d)));
        self.set("FontDescriptor", FD_ID)
    }
    fn cmap(mut self, entries: &[(u8, u16)]) -> Self {
        let mut s = String::from(
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
             1 begincodespacerange <00> <FF> endcodespacerange ",
        );
        let _ = write!(&mut s, "{} beginbfchar ", entries.len());
        for &(code, uni) in entries {
            let _ = write!(&mut s, "<{code:02X}> <{uni:04X}> ");
        }
        s.push_str("endbfchar endcmap end end");
        let stream = Object::Stream(Stream::new(dictionary! {}, s.into_bytes()));
        self.extra.push((CMAP_ID, stream));
        self.set("ToUnicode", CMAP_ID)
    }
    fn obj(mut self, id: ObjectId, obj: Object) -> Self {
        self.extra.push((id, obj));
        self
    }
    fn build(self, show_bytes: &[u8]) -> (Vec<u8>, ObjectId) {
        let mut doc = Document::with_version("1.7");
        if let Some(max_id) = self.extra.iter().map(|((n, _), _)| *n).max() {
            doc.max_id = doc.max_id.max(max_id);
        }
        doc.objects.extend(self.extra);
        let font_id = doc.add_object(self.dict);
        let mut hex = String::with_capacity(show_bytes.len() * 2);
        for &b in show_bytes {
            let _ = write!(&mut hex, "{b:02X}");
        }
        let content = format!("BT /F1 1000 Tf 0 0 Td <{hex}> Tj ET");
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        let (pages_id, page_id) = (doc.new_object_id(), doc.new_object_id());
        let pages = dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 };
        doc.objects.insert(pages_id, Object::Dictionary(pages));
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 100_000.into(), 100_000.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
                "Contents" => content_id,
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        (bytes, page_id)
    }
    fn expect(self, label: &str, probe: &[u8], want_str: &str, want_w: f64) {
        let (pdf, _) = self.build(probe);
        let env = run_op54(&pdf);
        assert_eq!(env["kind"], "text", "{label}: expected text, got {env}");
        let item = &env["content"]["items"][0];
        assert_eq!(item["str"], want_str, "{label}: str mismatch");
        let got_w = item["width"].as_f64().unwrap();
        assert!(
            (got_w - want_w).abs() < 1e-6,
            "{label}: want {want_w}, got {got_w}"
        );
    }
    fn decline(self, label: &str, probe: &[u8], expected: Decline) {
        let (pdf, page_id) = self.build(probe);
        assert_eq!(extract_decline(&pdf, page_id), Err(expected), "{label}");
        assert_eq!(run_op54(&pdf)["kind"], "unsupported", "op54 {label}");
    }
}

fn tt(base: &str) -> FontSpec {
    FontSpec::new("TrueType", base)
}

fn run_op54(pdf: &[u8]) -> Value {
    let raw = crate::pdf_source::read_viewer_data(pdf, pdf.len() as u64, OP54_QUERY).unwrap();
    serde_json::from_slice(&raw).unwrap()
}

fn extract_decline(pdf: &[u8], page_id: ObjectId) -> std::result::Result<PdfTextContent, Decline> {
    let source = SourcePdf::open_plaintext(pdf, pdf.len() as u64).unwrap();
    let opts = TextOptions {
        disable_normalization: true,
        ..TextOptions::default()
    };
    extract_page_content(&source, page_id, &opts, Limits::PRODUCTION)
}

#[test]
fn standard_alias_table_matches_pdfjs_get_std_font_map_for_type1_and_truetype() {
    // Ground-truth widths and decoded text from pinned pdfjs-dist 6.3.323 at 1000pt
    // across all 72 getStdFontMap entries plus comma/underscore/whitespace normalizations.
    const GROUPS: &[AliasGroup] = &[
        AliasGroup::latin(
            "Helvetica|Arial|ArialMT|ArialNarrow|ArialBlack|Arial-Black|Arial,Black|ArialUnicodeMS",
            3136.0,
        ),
        AliasGroup::latin(
            "Helvetica-Bold|Helvetica,Bold|HelveticaLTStd-Bold|Arial-Bold|Arial,Bold|Arial_Bold|\
             Arial-BoldMT|Arial-BoldMT-Bold|ArialNarrow-Bold|ArialBlack-Bold|Arial-Black-Bold|\
             ArialUnicodeMS-Bold",
            3294.0,
        ),
        AliasGroup::latin(
            "Helvetica-Oblique|Helvetica-Italic|Arial-Italic|Arial-ItalicMT|Arial-ItalicMT-Italic|\
             ArialNarrow-Italic|ArialBlack-Italic|Arial-Black-Italic|ArialUnicodeMS-Italic",
            3136.0,
        ),
        AliasGroup::latin(
            "Helvetica-BoldOblique|Helvetica-BoldItalic|Arial-BoldItalic|Arial,BoldItalic|\
             Arial-BoldItalicMT|Arial-BoldItalicMT-BoldItalic|ArialNarrow-BoldItalic|\
             ArialBlack-BoldItalic|Arial-Black-BoldItalic|ArialUnicodeMS-BoldItalic",
            3294.0,
        ),
        AliasGroup::latin(
            "Times-Roman|TimesNewRoman|Times New Roman|TimesNewRomanPS|TimesNewRomanPSMT",
            3068.0,
        ),
        AliasGroup::latin(
            "Times-Bold|TimesNewRoman-Bold|Times New Roman,Bold|TimesNewRomanPS-Bold|\
             TimesNewRomanPS-BoldMT|TimesNewRomanPSMT-Bold",
            3222.0,
        ),
        AliasGroup::latin(
            "Times-Italic|TimesNewRoman-Italic|TimesNewRoman,Italic|TimesNewRomanPS-Italic|\
             TimesNewRomanPS-ItalicMT|TimesNewRomanPSMT-Italic",
            2880.0,
        ),
        AliasGroup::latin(
            "Times-BoldItalic|TimesNewRoman-BoldItalic|Times New Roman,BoldItalic|\
             TimesNewRomanPS-BoldItalic|TimesNewRomanPS-BoldItalicMT|TimesNewRomanPSMT-BoldItalic",
            3056.0,
        ),
        AliasGroup::latin(
            "Courier|Courier-Bold|Courier-Oblique|Courier-BoldOblique|Courier-Italic|\
             Courier-BoldItalic|CourierNew|Courier New|CourierNew-Bold|Courier New,Bold|\
             CourierNew-Italic|CourierNew-BoldItalic|CourierNewPSMT|CourierNewPS-BoldMT|\
             CourierNewPS-ItalicMT|CourierNewPS-BoldItalicMT",
            3600.0,
        ),
        AliasGroup::symbol(
            "Symbol|Symbol-Bold|Symbol-Italic|Symbol-BoldItalic|Symbol,Bold",
            2569.0,
        ),
    ];

    for g in GROUPS {
        for base in g.names.split('|') {
            for subtype in ["Type1", "TrueType"] {
                let mut spec = FontSpec::new(subtype, base);
                if let Some(enc) = g.enc {
                    spec = spec.enc(enc);
                }
                spec.expect(&format!("{subtype}/{base}"), g.probe, g.text, g.width);
            }
        }
    }

    const DINGBATS_MAP: &[(u8, u16)] = &[
        (b'A', 0x2721),
        (b'B', 0x2722),
        (b'a', 0x2741),
        (b'b', 0x2742),
    ];
    for subtype in ["Type1", "TrueType"] {
        let lbl = format!("{subtype}/ZapfDingbats");
        FontSpec::new(subtype, "ZapfDingbats")
            .cmap(DINGBATS_MAP)
            .expect(&lbl, SYMBOL_PROBE, DINGBATS_TEXT, 3056.0);
    }
}

#[test]
fn truetype_missing_widths_descriptor_and_encoding_parity_matches_pdfjs() {
    let diff_w = || Object::Array(vec![65.into(), Object::Name(b"W".to_vec())]);
    let null_ff: &[(&str, Object)] = &[("FontFile2", Object::Null), ("MissingWidth", 500.into())];
    let ind_enc =
        Object::Dictionary(dictionary! { "Type" => "Encoding", "Differences" => DIFF_ID });

    tt("ArialMT").expect("ArialMT absent", SHORT_PROBE, "WA\u{2019}i", 2055.0);
    tt("TimesNewRomanPSMT").expect("TNR absent", SHORT_PROBE, "WA\u{2019}i", 2277.0);
    for &(name, w) in &[("ArialMT", 2024.0), ("TimesNewRomanPSMT", 2124.0)] {
        tt(name)
            .set("Widths", Object::Null)
            .fd(name, 0, null_ff)
            .expect(&format!("{name} Flags=0"), SHORT_PROBE, "WA'i", w);
    }
    tt("ArialMT")
        .enc("WinAnsiEncoding")
        .set("FirstChar", 65)
        .set("LastChar", 65)
        .set("Widths", vec![777.into()])
        .expect("explicit /Widths", b"A", "A", 777.0);
    tt("ArialMT")
        .fd("Arial", 32, &[])
        .set("Encoding", dictionary! {})
        .expect("Flags=32 alias fd", SHORT_PROBE, "WA\u{2019}i", 2055.0);
    tt("ArialMT")
        .fd("ArialMT", 0, &[])
        .set("Encoding", EXTRA_ID)
        .obj(EXTRA_ID, ind_enc)
        .obj(DIFF_ID, diff_w())
        .expect("Flags=0 indirect Diff", SHORT_PROBE, "WW'i", 2301.0);
    tt("ArialMT")
        .fd("ArialMT", 36, &[])
        .set("Encoding", dictionary! { "Differences" => diff_w() })
        .expect("Flags=36 Diff", SHORT_PROBE, "WW\u{2019}i", 2332.0);
    tt("ArialMT")
        .enc("MacRomanEncoding")
        .set("FontDescriptor", Object::Null)
        .expect(
            "MacRoman null fd",
            LATIN_PROBE,
            "WA'i\u{00C4}\u{00C8}",
            3358.0,
        );
    tt("Symbol-Bold").fd("Symbol-Bold", 4, &[]).expect(
        "Symbol-Bold Flags=4",
        SYMBOL_PROBE,
        SYMBOL_TEXT,
        2569.0,
    );
    tt("Symbol")
        .enc("WinAnsiEncoding")
        .expect("Symbol WinAnsi", SYMBOL_PROBE, SYMBOL_TEXT, 2569.0);
    tt("CourierNewPSMT")
        .fd("CourierNewPSMT", 4, &[])
        .cmap(&[(0x41, 0x0041)])
        .expect("Courier Flags=4 ToUnicode", b"A", "A", 600.0);
}

#[test]
fn declines_subset_embedded_nonstandard_conflicting_and_malformed_negative_controls() {
    use Decline::{BudgetExceeded, UnsupportedFont, UnsupportedFontMetrics as Bad};

    // 1. Subset-prefixed, non-standard, unknown, and absent BaseFont names must decline.
    const BAD_NAMES: &str = "ABCDEF+ArialMT|ABCDEF+Arial-BoldMT|ABCDEF+TimesNewRomanPSMT|\
        ABCDEF+Times-Roman|ABCDEF+CourierNewPSMT|ABCDEF+Courier|ABCDEF+Symbol|Calibri|\
        Calibri-Bold|Georgia|ComicSansMS|LucidaConsole|TrebuchetMS|SymbolMT|Arial-Medium|\
        ArialMT-Bold|Arial Bold|CourierNewMT|UnknownFont|MyCustomSerif|";
    for bad in BAD_NAMES.split('|') {
        tt(bad)
            .enc("WinAnsiEncoding")
            .decline(bad, SHORT_PROBE, Bad);
    }

    // 2. Embedded FontFile / FontFile2 / FontFile3 must decline without reading stream bytes.
    struct GuardedSlice<'a> {
        bytes: &'a [u8],
        forbidden: (u64, u64),
        touched: AtomicBool,
    }
    impl GuardedSlice<'_> {
        fn check(&self, offset: u64, len: u64) {
            if offset < self.forbidden.1 && offset.saturating_add(len) > self.forbidden.0 {
                self.touched.store(true, Ordering::SeqCst);
            }
        }
    }
    impl ByteSource for &GuardedSlice<'_> {
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            self.check(offset, buf.len() as u64);
            self.bytes.read_at(offset, buf)
        }
        fn copy_range(
            &self,
            offset: u64,
            len: u64,
            out: &mut impl std::io::Write,
        ) -> std::io::Result<()> {
            self.check(offset, len);
            self.bytes.copy_range(offset, len, out)
        }
    }
    for key in ["FontFile", "FontFile2", "FontFile3"] {
        let payload = Object::Stream(Stream::new(dictionary! {}, vec![b'X'; 192 * 1024]));
        let (pdf, page_id) = tt("ArialMT")
            .enc("WinAnsiEncoding")
            .fd("ArialMT", 32, &[(key, EXTRA_ID.into())])
            .obj(EXTRA_ID, payload)
            .build(SHORT_PROBE);
        assert_eq!(extract_decline(&pdf, page_id), Err(Bad), "embedded {key}");
        let pos = pdf
            .windows(64)
            .position(|w| w.iter().all(|&b| b == b'X'))
            .unwrap();
        let guarded = GuardedSlice {
            bytes: &pdf,
            forbidden: ((pos + 64 * 1024) as u64, (pos + 128 * 1024) as u64),
            touched: AtomicBool::new(false),
        };
        let raw =
            crate::pdf_source::read_viewer_data(&guarded, pdf.len() as u64, OP54_QUERY).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&raw).unwrap()["kind"],
            "unsupported",
            "{key}"
        );
        assert!(
            !guarded.touched.load(Ordering::SeqCst),
            "sparse op54 read {key} bytes"
        );
    }

    // 3. Malformed explicit /Widths, descriptor/encoding conflicts, unresolved/cyclic descriptors, and budgets.
    let wa = || tt("ArialMT").enc("WinAnsiEncoding");
    let bad_w = vec![500.into(), Object::Name(b"bad".to_vec())];
    let notdef = dictionary! {
        "BaseEncoding" => "WinAnsiEncoding",
        "Differences" => vec![65.into(), Object::Name(b".notdef".to_vec())],
    };
    let over_diff = dictionary! {
        "BaseEncoding" => "WinAnsiEncoding",
        "Differences" => vec![Object::Name(b"A".to_vec()); MAX_DIFFERENCES_LEN + 1],
    };
    let mut deep_fd = wa().set("FontDescriptor", FD_ID);
    for i in 0..=MAX_REF_DEPTH as u32 {
        deep_fd = deep_fd.obj((50 + i, 0), Object::Reference((51 + i, 0)));
    }
    let tail_fd =
        dictionary! { "Type" => "FontDescriptor", "FontName" => "ArialMT", "Flags" => 32 };
    deep_fd = deep_fd.obj((51 + MAX_REF_DEPTH as u32, 0), Object::Dictionary(tail_fd));

    wa().set("Widths", 123)
        .decline("Widths int", SHORT_PROBE, Bad);
    wa().set("FirstChar", 65)
        .set("Widths", Vec::<Object>::new())
        .decline("Widths empty", SHORT_PROBE, Bad);
    wa().set("FirstChar", 65)
        .set("Widths", bad_w)
        .decline("Widths non-num", SHORT_PROBE, Bad);
    wa().set("Widths", vec![500.into(), 600.into()]).decline(
        "Widths no FirstChar",
        SHORT_PROBE,
        Bad,
    );
    tt("ArialMT")
        .enc("StandardEncoding")
        .fd("ArialMT", 0, &[])
        .decline("StandardEnc+Flags=0", SHORT_PROBE, Bad);
    tt("Symbol-Bold")
        .enc("WinAnsiEncoding")
        .decline("Symbol-Bold WinAnsi", SYMBOL_PROBE, Bad);
    tt("Symbol-Bold")
        .fd("Symbol-Bold", 32, &[])
        .decline("Symbol-Bold Flags=32", SYMBOL_PROBE, Bad);
    wa().fd("Symbol", 32, &[])
        .decline("ArialMT fd Symbol", SHORT_PROBE, Bad);
    tt("Symbol")
        .fd("Helvetica", 32, &[])
        .decline("Symbol fd Helvetica", SYMBOL_PROBE, Bad);
    tt("ArialMT")
        .fd("ArialMT", 4, &[])
        .cmap(&[(0x41, 0x0041)])
        .decline("Symbolic Latin+ToUnicode", b"A", Bad);
    tt("ArialMT")
        .enc("MacExpertEncoding")
        .decline("MacExpertEncoding", SHORT_PROBE, Bad);
    tt("ArialMT")
        .enc("CustomEncoding")
        .cmap(&[(0x41, 0x0041)])
        .decline("Unknown Enc+ToUnicode", b"A", Bad);
    tt("ArialMT")
        .set("Encoding", notdef)
        .decline("Shown .notdef", b"A", Bad);
    wa().set("FontDescriptor", 42)
        .decline("Non-dict fd", SHORT_PROBE, Bad);
    wa().set("FontDescriptor", FD_ID)
        .obj(FD_ID, Object::Reference(FD_ID))
        .decline("Cyclic fd", SHORT_PROBE, Bad);
    deep_fd.decline("Unresolved over-depth fd", SHORT_PROBE, Bad);
    tt("ArialMT")
        .set("Encoding", over_diff)
        .decline("Oversized Diff", b"A", BudgetExceeded);
    FontSpec::new("MMType1", "Helvetica")
        .enc("WinAnsiEncoding")
        .decline("MMType1", SHORT_PROBE, UnsupportedFont);
}
