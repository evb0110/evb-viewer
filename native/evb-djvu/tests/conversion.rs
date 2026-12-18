#![cfg(any(not(target_arch = "wasm32"), feature = "conversion"))]
use evb_djvu::{
    convert, convert_to_file, convert_with_resolver, ConversionOptions, Error, PdfStrategy,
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
    assert!(result.source_text_not_preserved);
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
    let payload = djvu_rs::bzz_encode::bzz_encode(&tree);
    let mut index = INDIRECT.to_vec();
    if !index.len().is_multiple_of(2) {
        index.push(0);
    }
    index.extend_from_slice(b"NAVM");
    index.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    index.extend(payload);
    let length = (index.len() - 12) as u32;
    index[8..12].copy_from_slice(&length.to_be_bytes());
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
