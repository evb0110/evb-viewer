#![cfg(any(not(target_arch = "wasm32"), feature = "conversion"))]
use evb_djvu::{
    convert, convert_to_file, convert_with_resolver, render, ConversionOptions, Error, Mode,
    PdfStrategy, RenderOptions,
};
use lopdf::{decode_text_string, Dictionary, Document, ObjectId, Stream};
use std::fs;

const BOOK: &[u8] =
    include_bytes!("../../../tests/fixtures/djvu/sources/bookmark-component-ids.djvu");
const MIXED: &[u8] =
    include_bytes!("../../../tests/fixtures/djvu/sources/searchable-mixed-dpi.djvu");
const PHOTO: &[u8] = include_bytes!("../../../tests/fixtures/djvu/sources/photo-art.djvu");
const LAYERED: &[u8] = include_bytes!("../../../tests/fixtures/djvu/sources/layered.djvu");
const INDIRECT: &[u8] = include_bytes!("../../../tests/fixtures/djvu/sources/indirect/index.djvu");
const DENSE: &[u8] = include_bytes!("../../../tests/fixtures/djvu/limits/dense-jb2-records.djvu");
const REFINED: &[u8] =
    include_bytes!("../../../tests/fixtures/djvu/limits/refined-jb2-symbols.djvu");

fn compact() -> ConversionOptions {
    ConversionOptions {
        pdf_strategy: PdfStrategy::CompactDjvuAware,
        ..Default::default()
    }
}
fn read(bytes: &[u8]) -> Document {
    Document::load_mem(bytes).unwrap()
}
fn dictionary(pdf: &Document, id: ObjectId) -> &Dictionary {
    pdf.get_object(id).unwrap().as_dict().unwrap()
}
fn reference(dict: &Dictionary, name: &[u8]) -> ObjectId {
    dict.get(name).unwrap().as_reference().unwrap()
}
fn images(pdf: &Document, page: u32) -> Vec<&Stream> {
    let page = dictionary(pdf, pdf.get_pages()[&page]);
    let xobjects = page
        .get(b"Resources")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"XObject")
        .unwrap()
        .as_dict()
        .unwrap();
    xobjects
        .iter()
        .map(|(_, id)| {
            pdf.get_object(id.as_reference().unwrap())
                .unwrap()
                .as_stream()
                .unwrap()
        })
        .collect()
}

#[test]
fn component_and_numeric_links_follow_reordered_pages_without_external_actions() {
    let options: ConversionOptions =
        serde_json::from_str(r#"{"pageNumbers":[3,0,2,2,9],"pdfStrategy":"auto"}"#).unwrap();
    let mut calls = vec![];
    let result = convert(BOOK, &options, |n, t| {
        calls.push((n, t));
        true
    })
    .unwrap();
    assert_eq!(result.strategy, PdfStrategy::Direct);
    assert_eq!(result.page_count, 2);
    assert_eq!(calls, [(0, 2), (1, 2), (2, 2)]);
    let pdf = read(&result.pdf);
    let pages = pdf.get_pages();
    let root = reference(pdf.catalog().unwrap(), b"Outlines");
    let mut item = reference(dictionary(&pdf, root), b"First");
    let mut previous = None;
    for (i, (title, target)) in [
        ("Page one", None),
        ("Page two component target", Some(pages[&2])),
        ("Page three numeric control", Some(pages[&1])),
    ]
    .into_iter()
    .enumerate()
    {
        let node = dictionary(&pdf, item);
        assert_eq!(
            decode_text_string(node.get(b"Title").unwrap()).unwrap(),
            title
        );
        assert_eq!(reference(node, b"Parent"), root);
        assert!(node.get(b"A").is_err());
        assert_eq!(
            node.get(b"Prev").ok().map(|o| o.as_reference().unwrap()),
            previous
        );
        assert_eq!(
            node.get(b"Dest")
                .ok()
                .map(|o| o.as_array().unwrap()[0].as_reference().unwrap()),
            target
        );
        previous = Some(item);
        if i < 2 {
            item = reference(node, b"Next");
        } else {
            assert_eq!(item, reference(dictionary(&pdf, root), b"Last"));
        }
    }
    let result = convert(
        BOOK,
        &ConversionOptions {
            preserve_bookmarks: false,
            ..Default::default()
        },
        |_, _| true,
    )
    .unwrap();
    assert!(read(&result.pdf)
        .catalog()
        .unwrap()
        .get(b"Outlines")
        .is_err());
}

#[test]
fn direct_export_preserves_physical_sizes_and_reports_only_selected_text() {
    let options = ConversionOptions {
        subsample: 2,
        ..Default::default()
    };
    let result = convert(MIXED, &options, |_, _| true).unwrap();
    // Nothing draws the text here, so the page that has some is named.
    assert!(result.source_text_not_preserved);
    assert_eq!(result.source_text_lost_pages, [1]);
    let pdf = read(&result.pdf);
    for (n, width, height, points) in [(1, 320, 240, [640., 480.]), (2, 256, 256, [122.88, 122.88])]
    {
        let page = dictionary(&pdf, pdf.get_pages()[&n]);
        let bbox = page.get(b"MediaBox").unwrap().as_array().unwrap();
        assert_eq!(
            [bbox[2].as_float().unwrap(), bbox[3].as_float().unwrap()],
            points
        );
        let stream = images(&pdf, n)[0];
        assert_eq!(
            stream.dict.get(b"Filter").unwrap().as_name().unwrap(),
            b"DCTDecode"
        );
        let mut decoder = zune_jpeg::JpegDecoder::new(
            zune_jpeg::zune_core::bytestream::ZCursor::new(&stream.content),
        );
        assert_eq!(decoder.decode().unwrap().len(), width * height * 3);
        assert_eq!(decoder.info().unwrap().width as usize, width);
    }
    let one = convert(
        MIXED,
        &ConversionOptions {
            page_numbers: Some(vec![2]),
            ..options
        },
        |_, _| true,
    )
    .unwrap();
    assert!(!one.source_text_not_preserved);
    assert!(one.source_text_lost_pages.is_empty());
}

#[test]
fn compact_preserves_masks_and_selects_background_or_photo() {
    for (input, n, layers, mask) in [
        (MIXED, 2, 1, true),
        (LAYERED, 1, 2, true),
        (PHOTO, 1, 1, false),
    ] {
        let result = convert(input, &compact(), |_, _| true).unwrap();
        assert_eq!(result.strategy, PdfStrategy::CompactDjvuAware);
        let pdf = read(&result.pdf);
        let streams = images(&pdf, n);
        assert_eq!(streams.len(), layers);
        if mask {
            let image = streams.last().unwrap();
            assert!(image.dict.get(b"ImageMask").unwrap().as_bool().unwrap());
            let decoded =
                jbig2_codec::decode_pdf_generic(&image.content, Default::default()).unwrap();
            let mut doc = evb_djvu::Document::open(input).unwrap();
            let original = doc
                .page(n as usize, |_| unreachable!())
                .unwrap()
                .extract_mask()
                .unwrap()
                .unwrap();
            assert_eq!(decoded.rows, original.data);
        }
        if !mask || layers > 1 {
            assert_eq!(
                streams[0].dict.get(b"Filter").unwrap().as_name().unwrap(),
                b"DCTDecode"
            );
        }
    }
}

#[test]
fn bounded_output_retries_only_too_large_and_truncates_the_file() {
    let mut options = ConversionOptions {
        subsample: 4,
        ..Default::default()
    };
    let direct = convert(PHOTO, &options, |_, _| true).unwrap();
    options.pdf_strategy = PdfStrategy::CompactDjvuAware;
    let larger = convert(PHOTO, &options, |_, _| true).unwrap();
    assert!(larger.pdf.len() > direct.pdf.len());
    options.max_output_bytes = direct.pdf.len() as u64;
    let path = std::env::temp_dir().join(format!("evb-djvu-{}.pdf", std::process::id()));
    let mut file = fs::File::create_new(&path).unwrap();
    let result =
        convert_to_file(PHOTO, &options, |_| unreachable!(), |_, _| true, &mut file).unwrap();
    assert_eq!(result.strategy, PdfStrategy::Direct);
    assert_eq!(fs::read(&path).unwrap(), direct.pdf);
    drop(file);
    fs::remove_file(path).unwrap();

    // The second checkpoint is the retry boundary, even on a one-page job.
    let mut progress = Vec::new();
    assert!(matches!(
        convert(PHOTO, &options, |done, total| {
            progress.push((done, total));
            progress.len() == 1
        }),
        Err(Error::Cancelled)
    ));
    assert_eq!(progress, [(0, 1), (0, 1)]);
    options.max_output_bytes -= 1;
    assert!(matches!(
        convert(PHOTO, &options, |_, _| true),
        Err(Error::OutputTooLarge)
    ));
    assert!(matches!(
        convert(MIXED, &compact(), |done, _| done < 1),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        convert(
            BOOK,
            &ConversionOptions {
                page_numbers: Some(vec![0, 99]),
                ..Default::default()
            },
            |_, _| true
        ),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn indirect_components_are_resolved_by_id() {
    let dir = std::path::Path::new("../../tests/fixtures/djvu/sources/indirect");
    let result = convert_with_resolver(
        INDIRECT,
        &compact(),
        |id| Ok(fs::read(dir.join(id))?),
        |_, _| true,
    )
    .unwrap();
    assert_eq!(read(&result.pdf).get_pages().len(), 2);
    assert!(matches!(
        convert(INDIRECT, &compact(), |_, _| true),
        Err(Error::Missing(_))
    ));
}

#[test]
fn unicode_source_metadata_survives_the_pdf_round_trip() {
    let mut input = PHOTO.to_vec();
    let payload = "(metadata (Title \"Résumé\") (Author \"Բարև\"))".as_bytes();
    if !input.len().is_multiple_of(2) {
        input.push(0);
    }
    input.extend_from_slice(b"ANTa");
    input.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    input.extend_from_slice(payload);
    let len = (input.len() - 12) as u32;
    input[8..12].copy_from_slice(&len.to_be_bytes());
    let result = convert(&input, &Default::default(), |_, _| true).unwrap();
    let pdf = read(&result.pdf);
    let info = dictionary(&pdf, reference(&pdf.trailer, b"Info"));
    for (key, value) in [(b"Author".as_slice(), "Բարև"), (b"Title", "Résumé")] {
        assert_eq!(decode_text_string(info.get(key).unwrap()).unwrap(), value);
    }
}

/// The indirect book with these bookmarks.
fn with_outline(tree: &[u8]) -> Vec<u8> {
    let payload = djvu_rs::bzz_encode::bzz_encode(tree);
    let mut index = INDIRECT.to_vec();
    if !index.len().is_multiple_of(2) {
        index.push(0);
    }
    index.extend_from_slice(b"NAVM");
    index.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    index.extend(payload);
    let length = (index.len() - 12) as u32;
    index[8..12].copy_from_slice(&length.to_be_bytes());
    index
}

#[test]
fn a_bookmark_can_name_a_page_by_its_title() {
    // The second page is titled "1", which is not the file's first page.
    let mut directory = vec![0; 6];
    directory.extend([0x41, 0x41]);
    directory.extend(b"low-dpi.djvu\0iv\0high-dpi.djvu\x001\0");
    let mut outline = vec![0, 3];
    for (title, url) in [
        ("Preface", "#iv"),
        ("Start", "#1"),
        ("By id", "#low-dpi.djvu"),
    ] {
        outline.push(0);
        for text in [title, url] {
            outline.extend([0, 0, text.len() as u8]);
            outline.extend(text.as_bytes());
        }
    }
    let mut index = b"AT&TFORM\0\0\0\0DJVM".to_vec();
    let mut chunk = |name: &[u8], head: &[u8], packed: &[u8]| {
        if !index.len().is_multiple_of(2) {
            index.push(0);
        }
        index.extend(name);
        index.extend(((head.len() + packed.len()) as u32).to_be_bytes());
        index.extend(head);
        index.extend(packed);
    };
    chunk(
        b"DIRM",
        &[1, 0, 2],
        &djvu_rs::bzz_encode::bzz_encode(&directory),
    );
    chunk(b"NAVM", &[], &djvu_rs::bzz_encode::bzz_encode(&outline));
    let length = (index.len() - 12) as u32;
    index[8..12].copy_from_slice(&length.to_be_bytes());
    let dir = std::path::Path::new("../../tests/fixtures/djvu/sources/indirect");
    let result = convert_with_resolver(
        &index,
        &compact(),
        |id| Ok(fs::read(dir.join(id))?),
        |_, _| true,
    )
    .unwrap();
    let pdf = read(&result.pdf);
    let pages = pdf.get_pages();
    let root = dictionary(&pdf, reference(pdf.catalog().unwrap(), b"Outlines"));
    let mut item = dictionary(&pdf, reference(root, b"First"));
    let mut targets = Vec::new();
    loop {
        let place = item
            .get(b"Dest")
            .ok()
            .map(|dest| dest.as_array().unwrap()[0].as_reference().unwrap());
        targets.push(
            place
                .and_then(|id| pages.iter().find(|(_, page)| **page == id))
                .map(|(n, _)| *n),
        );
        let Ok(next) = item.get(b"Next") else { break };
        item = dictionary(&pdf, next.as_reference().unwrap());
    }
    assert_eq!(targets, [Some(1), Some(2), Some(1)]);
}

#[test]
fn nested_indirect_outline_keeps_a_heading_without_a_selected_destination() {
    let mut tree = vec![0, 2];
    for (children, title, url) in [
        (1, "Հատոր", "#low-dpi.djvu"),
        (0, "Second", "#high-dpi.djvu"),
    ] {
        tree.push(children);
        for text in [title, url] {
            tree.extend_from_slice(&[0, 0, text.len() as u8]);
            tree.extend_from_slice(text.as_bytes());
        }
    }
    let index = with_outline(&tree);
    let dir = std::path::Path::new("../../tests/fixtures/djvu/sources/indirect");
    let result = convert_with_resolver(
        &index,
        &ConversionOptions {
            page_numbers: Some(vec![2]),
            ..compact()
        },
        |id| Ok(fs::read(dir.join(id))?),
        |_, _| true,
    )
    .unwrap();
    let pdf = read(&result.pdf);
    let root = dictionary(&pdf, reference(pdf.catalog().unwrap(), b"Outlines"));
    let parent = reference(root, b"First");
    let heading = dictionary(&pdf, parent);
    assert_eq!(
        decode_text_string(heading.get(b"Title").unwrap()).unwrap(),
        "Հատոր"
    );
    assert!(heading.get(b"Dest").is_err());
    assert_eq!(root.get(b"Count").unwrap().as_i64().unwrap(), 2);
    assert_eq!(heading.get(b"Count").unwrap().as_i64().unwrap(), 1);
    let child = dictionary(&pdf, reference(heading, b"First"));
    assert_eq!(reference(child, b"Parent"), parent);
    assert_eq!(
        child.get(b"Dest").unwrap().as_array().unwrap()[0]
            .as_reference()
            .unwrap(),
        pdf.get_pages()[&1]
    );
}

#[test]
fn bookmarks_open_the_web_addresses_they_had() {
    let bookmarks = [
        ("https://example.org/a(b", true),
        ("MAILTO:reader@example.org", true),
        ("file:///x", false),
        ("javascript:x", false),
        ("chapter", false),
    ];
    let mut tree = vec![0, bookmarks.len() as u8];
    for (url, _) in bookmarks {
        tree.push(0);
        for text in ["Title", url] {
            tree.extend_from_slice(&[0, 0, text.len() as u8]);
            tree.extend_from_slice(text.as_bytes());
        }
    }
    let dir = std::path::Path::new("../../tests/fixtures/djvu/sources/indirect");
    let result = convert_with_resolver(
        &with_outline(&tree),
        &compact(),
        |id| Ok(fs::read(dir.join(id))?),
        |_, _| true,
    )
    .unwrap();
    let pdf = read(&result.pdf);
    let root = dictionary(&pdf, reference(pdf.catalog().unwrap(), b"Outlines"));
    let mut next = root.get(b"First").ok();
    for (url, opens) in bookmarks {
        let item = dictionary(&pdf, next.unwrap().as_reference().unwrap());
        let address = item.get(b"A").ok().map(|action| {
            let action = action.as_dict().unwrap();
            assert_eq!(action.get(b"S").unwrap().as_name().unwrap(), b"URI");
            action.get(b"URI").unwrap().as_str().unwrap()
        });
        assert_eq!(address, opens.then_some(url.as_bytes()), "{url}");
        assert!(item.get(b"Dest").is_err());
        next = item.get(b"Next").ok();
    }
    assert!(next.is_none());
}

#[test]
fn a_damaged_table_of_contents_leaves_the_pages_of_an_indirect_book() {
    let entry = b"\0\0\0\x05Title\0\0\x0d#low-dpi.djvu";
    let sound = [&[0, 1], entry.as_slice()].concat();
    let cut_off = &sound[..8];
    let one_too_many = [&[0, 2], entry.as_slice()].concat();
    for (tree, entries) in [(&sound[..], 1), (cut_off, 0), (&one_too_many[..], 0)] {
        let book = evb_djvu::Document::open(&with_outline(tree)).unwrap();
        assert_eq!((book.page_count, book.outline.len()), (2, entries));
    }
}

#[test]
fn rotated_compact_photo_keeps_upright_dimensions_and_ink() {
    let mut input = PHOTO.to_vec();
    let info = input.windows(4).position(|id| id == b"INFO").unwrap();
    input[info + 8 + 9] = 5;
    let result = convert(&input, &compact(), |_, _| true).unwrap();
    let pdf = read(&result.pdf);
    let image = images(&pdf, 1)[0];
    let mut decoder = zune_jpeg::JpegDecoder::new(zune_jpeg::zune_core::bytestream::ZCursor::new(
        &image.content,
    ));
    let pixels = decoder.decode().unwrap();
    let mut doc = evb_djvu::Document::open(&input).unwrap();
    let page = doc.page(1, |_| unreachable!()).unwrap();
    let size = decoder.info().unwrap();
    assert_eq!((size.width, size.height), (page.height(), page.width()));
    let upright = evb_djvu::render(page, &Default::default())
        .unwrap()
        .unwrap();
    assert_eq!(pixels.len(), upright.bytes.len());
    let error = pixels
        .iter()
        .zip(upright.bytes)
        .map(|(a, b)| u64::from(a.abs_diff(b)))
        .sum::<u64>();
    assert!(error < 5 * pixels.len() as u64);
}

fn append_anta(djvu: &[u8], sexp: &str) -> Vec<u8> {
    let mut out = djvu.to_vec();
    let payload = sexp.as_bytes();
    if !out.len().is_multiple_of(2) {
        out.push(0);
    }
    out.extend_from_slice(b"ANTa");
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    let len = (out.len() - 12) as u32;
    out[8..12].copy_from_slice(&len.to_be_bytes());
    out
}

fn build_shared_anno_djvi(sexp: &str) -> Vec<u8> {
    let payload = sexp.as_bytes();
    let pad = payload.len() & 1;
    let body_len = 4 + 8 + payload.len() + pad;
    let mut out = Vec::with_capacity(12 + body_len);
    out.extend_from_slice(b"AT&TFORM");
    out.extend_from_slice(&(body_len as u32).to_be_bytes());
    out.extend_from_slice(b"DJVI");
    out.extend_from_slice(b"ANTa");
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    if pad != 0 {
        out.push(0);
    }
    out
}

fn build_djvm_with_shared_anno(shared: &[u8], page1: &[u8], bundled: bool) -> Vec<u8> {
    let shared_form = &shared[4..];
    let page_form = &page1[4..];
    let mut dirm_plain = Vec::new();
    for size in [shared_form.len(), page_form.len()] {
        dirm_plain.extend_from_slice(&[
            ((size >> 16) & 0xFF) as u8,
            ((size >> 8) & 0xFF) as u8,
            (size & 0xFF) as u8,
        ]);
    }
    dirm_plain.push(3); // shared-anno
    dirm_plain.push(1); // page
    dirm_plain.extend_from_slice(b"shared.djvi\0page1.djvu\0");
    let dirm_bzz = djvu_rs::bzz_encode::bzz_encode(&dirm_plain);

    let dirm_payload_len = 3 + if bundled { 8 } else { 0 } + dirm_bzz.len();
    let dirm_padded = dirm_payload_len + (dirm_payload_len & 1);
    let mut dirm = Vec::with_capacity(dirm_payload_len);
    dirm.push(if bundled { 0x81 } else { 0x01 });
    dirm.extend_from_slice(&2u16.to_be_bytes());
    if bundled {
        let shared_off = 16 + 8 + dirm_padded;
        let page_off = shared_off + shared_form.len() + (shared_form.len() & 1);
        dirm.extend_from_slice(&(shared_off as u32).to_be_bytes());
        dirm.extend_from_slice(&(page_off as u32).to_be_bytes());
    }
    dirm.extend_from_slice(&dirm_bzz);

    let mut body = Vec::new();
    body.extend_from_slice(b"DIRM");
    body.extend_from_slice(&(dirm.len() as u32).to_be_bytes());
    body.extend_from_slice(&dirm);
    if dirm.len() & 1 != 0 {
        body.push(0);
    }
    if bundled {
        body.extend_from_slice(shared_form);
        if shared_form.len() & 1 != 0 {
            body.push(0);
        }
        body.extend_from_slice(page_form);
        if page_form.len() & 1 != 0 {
            body.push(0);
        }
    }
    let mut out = Vec::with_capacity(16 + body.len());
    out.extend_from_slice(b"AT&TFORM");
    out.extend_from_slice(&((4 + body.len()) as u32).to_be_bytes());
    out.extend_from_slice(b"DJVM");
    out.extend_from_slice(&body);
    out
}

#[test]
fn distinct_bibliographic_fields_stay_separate_and_subject_wins_in_pdf() {
    for sexp in [
        r#"(metadata (Subject "Historical print") (Description "Notes on edition") (Publisher "Acme") (Creator "Tool") (Producer "Orig") (Language "en"))"#,
        r#"(metadata (Description "Notes on edition") (Subject "Historical print") (Publisher "Acme") (Creator "Tool") (Producer "Orig") (Language "en"))"#,
    ] {
        let input = append_anta(PHOTO, sexp);
        let mut doc = evb_djvu::Document::open(&input).unwrap();
        let meta = doc.metadata(|_| unreachable!()).unwrap();
        assert_eq!(
            meta.get("Subject").map(String::as_str),
            Some("Historical print")
        );
        assert_eq!(
            meta.get("Description").map(String::as_str),
            Some("Notes on edition")
        );
        assert_eq!(meta.get("Publisher").map(String::as_str), Some("Acme"));
        assert_eq!(meta.get("Creator").map(String::as_str), Some("Tool"));
        assert_eq!(meta.get("Producer").map(String::as_str), Some("Orig"));
        assert_eq!(meta.get("Language").map(String::as_str), Some("en"));

        let converted = convert(&input, &Default::default(), |_, _| true).unwrap();
        let pdf = read(&converted.pdf);
        let info = dictionary(&pdf, reference(&pdf.trailer, b"Info"));
        assert_eq!(
            decode_text_string(info.get(b"Subject").unwrap()).unwrap(),
            "Historical print"
        );
        assert_eq!(
            decode_text_string(info.get(b"Description").unwrap()).unwrap(),
            "Notes on edition"
        );
        assert_eq!(
            decode_text_string(info.get(b"Publisher").unwrap()).unwrap(),
            "Acme"
        );
        assert_eq!(
            decode_text_string(info.get(b"Creator").unwrap()).unwrap(),
            "Tool"
        );
        assert_eq!(
            decode_text_string(info.get(b"Language").unwrap()).unwrap(),
            "en"
        );
        assert_eq!(
            decode_text_string(info.get(b"Producer").unwrap()).unwrap(),
            "EVB Viewer"
        );
    }

    // Description acts as PDF Subject fallback only when Subject is absent.
    let desc_only = append_anta(PHOTO, r#"(metadata (Description "Notes on edition"))"#);
    let desc_pdf = read(
        &convert(&desc_only, &Default::default(), |_, _| true)
            .unwrap()
            .pdf,
    );
    let desc_info = dictionary(&desc_pdf, reference(&desc_pdf.trailer, b"Info"));
    assert_eq!(
        decode_text_string(desc_info.get(b"Subject").unwrap()).unwrap(),
        "Notes on edition"
    );
    assert_eq!(
        decode_text_string(desc_info.get(b"Description").unwrap()).unwrap(),
        "Notes on edition"
    );

    // Distinct year and date stay separate with original keys in both orders.
    for sexp in [
        r#"(metadata (year "1898") (date "2025-03-07"))"#,
        r#"(metadata (date "2025-03-07") (year "1898"))"#,
    ] {
        let input = append_anta(PHOTO, sexp);
        let mut doc = evb_djvu::Document::open(&input).unwrap();
        let meta = doc.metadata(|_| unreachable!()).unwrap();
        assert_eq!(meta.get("year").map(String::as_str), Some("1898"));
        assert_eq!(meta.get("date").map(String::as_str), Some("2025-03-07"));
        assert!(!meta.contains_key("Year"));
    }

    // Merged shared-annotation + page-1 annotations in both indirect and bundled DJVM.
    for (shared_sexp, page_sexp, expected_subject, expected_description) in [
        (
            r#"(metadata (Subject "Shared subject") (year "1898"))"#,
            r#"(metadata (Description "Page notes") (date "2025-03-07"))"#,
            "Shared subject",
            "Page notes",
        ),
        (
            r#"(metadata (Description "Shared notes") (date "2025-03-07"))"#,
            r#"(metadata (Subject "Page subject") (year "1898"))"#,
            "Page subject",
            "Shared notes",
        ),
    ] {
        let shared = build_shared_anno_djvi(shared_sexp);
        let page1 = append_anta(PHOTO, page_sexp);
        for bundled in [false, true] {
            let djvm = build_djvm_with_shared_anno(&shared, &page1, bundled);
            let resolver = |id: &str| match id {
                "shared.djvi" => Ok(shared.clone()),
                "page1.djvu" => Ok(page1.clone()),
                other => Err(Error::Missing(other.to_owned())),
            };
            let mut doc = evb_djvu::Document::open(&djvm).unwrap();
            let meta = doc.metadata(resolver).unwrap();
            assert_eq!(
                meta.get("Subject").map(String::as_str),
                Some(expected_subject)
            );
            assert_eq!(
                meta.get("Description").map(String::as_str),
                Some(expected_description)
            );
            assert_eq!(meta.get("year").map(String::as_str), Some("1898"));
            assert_eq!(meta.get("date").map(String::as_str), Some("2025-03-07"));

            let converted =
                convert_with_resolver(&djvm, &Default::default(), resolver, |_, _| true).unwrap();
            let pdf = read(&converted.pdf);
            let info = dictionary(&pdf, reference(&pdf.trailer, b"Info"));
            assert_eq!(
                decode_text_string(info.get(b"Subject").unwrap()).unwrap(),
                expected_subject
            );
            assert_eq!(
                decode_text_string(info.get(b"Description").unwrap()).unwrap(),
                expected_description
            );
        }
    }
}

/// The damaged chunk holds only the title and author, so the pages still convert.
#[test]
fn a_damaged_annotation_chunk_does_not_stop_the_conversion() {
    for id in [b"ANTz", b"METz"] {
        let mut input = append_anta(PHOTO, r#"(metadata (Title "Kept"))"#);
        if !input.len().is_multiple_of(2) {
            input.push(0);
        }
        input.extend_from_slice(id);
        input.extend_from_slice(&2u32.to_be_bytes());
        // Zeroes, as a lost disk block leaves them, name a block size above the limit.
        input.extend_from_slice(&[0, 0]);
        let length = (input.len() - 12) as u32;
        input[8..12].copy_from_slice(&length.to_be_bytes());

        let pdf = read(&convert(&input, &compact(), |_, _| true).unwrap().pdf);
        assert_eq!(pdf.get_pages().len(), 1);
        let info = dictionary(&pdf, reference(&pdf.trailer, b"Info"));
        assert_eq!(
            decode_text_string(info.get(b"Title").unwrap()).unwrap(),
            "Kept"
        );
    }
}

#[test]
fn dense_jb2_page_over_64k_records_keeps_every_dot() {
    // DjVuLibre cjb2 writes 90,001 records for 3 x 3 dots on a 5 px pitch.
    let mut doc = evb_djvu::Document::open(DENSE).unwrap();
    let page = doc.page(1, |_| unreachable!()).unwrap();
    let options = RenderOptions {
        mode: Mode::Mask,
        ..Default::default()
    };
    let mask = render(page, &options).unwrap().unwrap();
    assert_eq!((mask.width, mask.height), (1500, 1500));
    for (i, pixel) in mask.bytes.chunks_exact(3).enumerate() {
        let dot = i % 1500 % 5 < 3 && i / 1500 % 5 < 3;
        assert_eq!(pixel[0] == 0, dot, "pixel {i}");
    }
    let pdf = read(&convert(DENSE, &compact(), |_, _| true).unwrap().pdf);
    assert_eq!(pdf.get_pages().len(), 1);
}

#[test]
fn large_jb2_page_of_refined_symbols_keeps_every_line() {
    // Three 3000 px frames, two of them refined from the first: 18 million refined
    // pixels, over the 16 million every page may have, on a page of 27 million.
    let mut doc = evb_djvu::Document::open(REFINED).unwrap();
    let page = doc.page(1, |_| unreachable!()).unwrap();
    let options = RenderOptions {
        mode: Mode::Mask,
        ..Default::default()
    };
    let mask = render(page, &options).unwrap().unwrap();
    assert_eq!((mask.width, mask.height), (9030, 3000));
    for (i, pixel) in mask.bytes.chunks_exact(3).enumerate() {
        let (frame, x, y) = (i % 9030 / 3010, i % 3010, i / 9030);
        let line = x < 3000 && (x < 3 || y < 3 || x >= 2997 || y >= 2997);
        let gap = y == 0 && x == 100 + frame;
        assert_eq!(pixel[0] == 0, line && !gap, "pixel {i}");
    }
}
