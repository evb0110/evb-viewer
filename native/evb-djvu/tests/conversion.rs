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
fn compact_preserves_white_lettering_on_black() {
    let mut mask = djvu_rs::Bitmap::new(384, 384);
    for y in 64..320 {
        for x in 96..288 {
            if !(136..248).contains(&x) || (172..212).contains(&y) {
                mask.set(x, y, true);
            }
        }
        // Vary the margin so the encoded mask exceeds the compact cutoff.
        for x in 0..32 {
            mask.set(x, y, (x * 37 + y * 53 + x * y) % 101 < 47);
        }
    }
    let input = letter_page(mask, 150, &[0; 3072], &[255; 3072]);
    let check = |rgb: &[u8]| {
        assert_eq!(rgb.len(), 384 * 384 * 3);
        let pixel = |x: usize, y: usize| rgb[(384 * y + x) * 3];
        assert!(pixel(112, 112) > 220 && pixel(192, 192) > 220);
        assert!(pixel(192, 112) < 35 && pixel(320, 192) < 35);
    };
    check_compact_lettering(input, check);
}

#[test]
fn compact_uses_only_covered_ink_and_keeps_one_white_letter_at_source_resolution() {
    let mut bg = [255; 3072];
    let mut fg = [12; 3072];
    for y in 14..18 {
        for x in 14..18 {
            let i = (y * 32 + x) * 3;
            bg[i..i + 3].fill(0);
            fg[i..i + 3].fill(255);
        }
    }
    for white in [false, true] {
        let mut mask = djvu_rs::Bitmap::new(384, 384);
        for top in (12..360).step_by(32) {
            for left in (12..360).step_by(24) {
                if (132..252).contains(&top) && (132..252).contains(&left) {
                    continue;
                }
                for y in 0..20 {
                    for x in 0..14 {
                        if !(4..10).contains(&x) || (8..12).contains(&y) {
                            mask.set(left + x, top + y, true);
                        }
                    }
                }
            }
        }
        if white {
            for y in 182..202 {
                for x in 185..199 {
                    if !(189..195).contains(&x) || (190..194).contains(&y) {
                        mask.set(x, y, true);
                    }
                }
            }
        }
        let input = letter_page(mask, 600, &bg, &fg);
        if white {
            check_compact_lettering(input, |rgb| {
                assert_eq!(rgb.len(), 384 * 384 * 3);
                let pixel = |x: usize, y: usize| rgb[(384 * y + x) * 3];
                assert!(pixel(192, 192) > 220 && pixel(192, 186) < 35);
                assert!(pixel(14, 20) < 40 && pixel(32, 20) > 220);
            });
        } else {
            let pdf = read(&convert(&input, &compact(), |_, _| true).unwrap().pdf);
            assert!(images(&pdf, 1).iter().any(|im| im.dict.has(b"ImageMask")));
        }
    }
}

#[test]
fn compact_keeps_close_gray_inks_distinct() {
    let mut mask = djvu_rs::Bitmap::new(384, 384);
    for y in 32..352 {
        for x in 0..340 {
            if x >= 40 || (x * 37 + y * 53 + x * y) % 101 < 47 {
                mask.set_black(x, y);
            }
        }
    }
    let mut fg = [110; 3072];
    for row in fg.chunks_exact_mut(32 * 3) {
        row[16 * 3..].fill(118);
    }
    check_compact_lettering(letter_page(mask, 400, &[255; 3072], &fg), |rgb| {
        let at = |x: usize| rgb[(192 * 384 + x) * 3];
        assert!(at(120).abs_diff(110) <= 1 && at(264).abs_diff(118) <= 1);
    });
}

fn margin_mask() -> djvu_rs::Bitmap {
    let mut mask = djvu_rs::Bitmap::new(384, 384);
    for y in 64..320 {
        for x in 0..32 {
            mask.set(x, y, (x * 37 + y * 53 + x * y) % 101 < 47);
        }
    }
    mask
}

fn paper(pixel: impl Fn(usize, usize) -> [u8; 3]) -> Vec<u8> {
    let mut data = Vec::new();
    for y in 0..384 {
        for x in 0..384 {
            data.extend(pixel(x, y));
            data.push(255);
        }
    }
    let bg = djvu_rs::Pixmap {
        width: 384,
        height: 384,
        data,
    };
    let chunks = djvu_rs::iw44_encode::encode_iw44_color(&bg, &Default::default());
    layered_page(
        margin_mask(),
        150,
        chunks.iter().map(|bytes| (b"BG44", bytes.as_slice())),
    )
}

#[test]
fn compact_keeps_a_small_page_number() {
    check_mark(
        30,
        (0..8)
            .map(|y| (180 + y / 3, 345 + y))
            .chain((176..184).map(|x| (x, 345)))
            .collect(),
    );
}
#[test]
fn compact_keeps_a_faint_stamp() {
    check_mark(
        232,
        (170..195)
            .flat_map(|x| [(x, 110), (x, 126)])
            .chain((110..127).flat_map(|y| [(170, y), (194, y)]))
            .collect(),
    );
}
#[test]
fn compact_keeps_a_thin_line() {
    check_mark(100, (0..95).map(|i| (70 + i, 61 + i)).collect());
}
fn check_mark(ink: u8, mark: Vec<(usize, usize)>) {
    let input = paper(|x, y| {
        if mark.contains(&(x, y)) {
            [ink; 3]
        } else {
            [255; 3]
        }
    });
    check_compact_lettering(input, |rgb| {
        let count = mark
            .iter()
            .filter(|&&(x, y)| rgb[(y * 384 + x) * 3] < 248)
            .count();
        assert!(count * 2 >= mark.len(), "only {count} pixels remain");
    });
}

#[test]
fn compact_omits_plain_yellowed_paper_slow_shading_and_iw44_noise() {
    for kind in 0..3 {
        let input = paper(|x, y| {
            if kind == 0 {
                return [250, 244, 226];
            }
            if kind == 1 {
                return [255 - ((x * 17 + y * 31 + x * y) % 5) as u8; 3];
            }
            let shade = (x / 40) as u8;
            [250 - shade, 244 - shade, 226 - shade]
        });
        let pdf = read(&convert(&input, &compact(), |_, _| true).unwrap().pdf);
        let streams = images(&pdf, 1);
        assert_eq!(streams.len(), 1);
        assert!(streams[0].dict.has(b"ImageMask"));
    }
}

#[test]
fn compact_preserves_light_lettering_with_more_than_six_gray_inks() {
    let mut mask = margin_mask();
    for y in 64..320 {
        for x in 64..320 {
            if x % 32 < 15 || (178..206).contains(&y) {
                mask.set_black(x, y);
            }
        }
    }
    let mut fg = [0; 3072];
    for (i, c) in fg.chunks_exact_mut(3).enumerate() {
        c.fill(140 + (i % 32) as u8 * 3);
    }
    check_compact_lettering(letter_page(mask, 150, &[0; 3072], &fg), |rgb| {
        for x in (68..320).step_by(32) {
            assert!(rgb[(112 * 384 + x) * 3] > 120, "lost light ink at {x}");
            assert!(rgb[(112 * 384 + x + 18) * 3] < 35);
        }
    });
}

#[test]
fn many_dark_grays_keep_one_area_weighted_stencil() {
    let mut mask = margin_mask();
    for y in 32..352 {
        for x in 32..352 {
            mask.set_black(x, y);
        }
    }
    let mut fg = [0; 3072];
    for (i, c) in fg.chunks_exact_mut(3).enumerate() {
        c.fill(30 + (i % 32).min(22) as u8);
    }
    let input = letter_page(mask, 150, &[255; 3072], &fg);
    let pdf = read(&convert(&input, &compact(), |_, _| true).unwrap().pdf);
    let streams = images(&pdf, 1);
    assert_eq!(streams.len(), 1);
    assert!(streams[0].dict.has(b"ImageMask"));
    check_compact_lettering(input, |rgb| {
        assert!((42..=49).contains(&rgb[(192 * 384 + 192) * 3]))
    });
}

#[test]
fn continuous_foreground_keeps_the_exact_glyph_mask_and_native_color_grid() {
    let mut mask = margin_mask();
    for y in 64..320 {
        for x in 64..320 {
            if x % 32 < 15 {
                mask.set_black(x, y);
            }
        }
    }
    let fg = djvu_rs::Pixmap {
        width: 32,
        height: 32,
        data: (0..1024)
            .flat_map(|i| [20 + (i % 32) as u8 * 7, 90, 175, 255])
            .collect(),
    };
    let chunks = djvu_rs::iw44_encode::encode_iw44_color(
        &fg,
        &djvu_rs::iw44_encode::Iw44EncodeOptions {
            slices_per_chunk: 99,
            total_slices: 99,
            ..Default::default()
        },
    );
    let mut bg = Vec::new();
    jpeg_encoder::Encoder::new(&mut bg, 95)
        .encode(&[0; 3072], 32, 32, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    let expected = mask.data.clone();
    let input = layered_page(
        mask,
        150,
        [(b"BGjp", bg.as_slice()), (b"FG44", chunks[0].as_slice())].into_iter(),
    );
    let pdf = read(&convert(&input, &compact(), |_, _| true).unwrap().pdf);
    let streams = images(&pdf, 1);
    assert_eq!(streams.len(), 2);
    let image = streams.iter().find(|s| s.dict.has(b"Mask")).unwrap();
    assert_eq!(image.dict.get(b"Width").unwrap().as_i64().unwrap(), 32);
    let clip = pdf
        .get_object(reference(&image.dict, b"Mask"))
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(
        jbig2_codec::decode_pdf_generic(&clip.content, Default::default())
            .unwrap()
            .rows,
        expected
    );
    let pixels = zune_jpeg::JpegDecoder::new(zune_jpeg::zune_core::bytestream::ZCursor::new(
        &image.content,
    ))
    .decode()
    .unwrap();
    assert!(pixels[3 * 26] > pixels[3 * 6] + 90);
}

fn letter_page(mask: djvu_rs::Bitmap, dpi: u16, bg: &[u8], fg: &[u8]) -> Vec<u8> {
    let layers = [(b"BGjp", bg), (b"FGjp", fg)].map(|(tag, plane)| {
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 95)
            .encode(plane, 32, 32, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        (tag, jpeg)
    });
    layered_page(
        mask,
        dpi,
        layers.iter().map(|(tag, bytes)| (*tag, bytes.as_slice())),
    )
}

fn layered_page<'a>(
    mask: djvu_rs::Bitmap,
    dpi: u16,
    layers: impl Iterator<Item = (&'a [u8; 4], &'a [u8])>,
) -> Vec<u8> {
    let sjbz = djvu_rs::jb2::encode::encode_jb2(&mask);
    assert!(sjbz.len() >= 128);
    let mut form = b"DJVU".to_vec();
    let mut chunk = |tag: &[u8; 4], data: &[u8]| {
        if !form.len().is_multiple_of(2) {
            form.push(0);
        }
        form.extend_from_slice(tag);
        form.extend_from_slice(&(data.len() as u32).to_be_bytes());
        form.extend_from_slice(data);
    };
    let [lo, hi] = dpi.to_le_bytes();
    chunk(b"INFO", &[1, 128, 1, 128, 26, 0, lo, hi, 22, 1]);
    chunk(b"Sjbz", &sjbz);
    for (tag, bytes) in layers {
        chunk(tag, bytes);
    }
    let mut input = b"AT&TFORM".to_vec();
    input.extend_from_slice(&(form.len() as u32).to_be_bytes());
    input.extend(form);
    input
}

fn check_compact_lettering(input: Vec<u8>, check: impl Fn(&[u8])) {
    let mut doc = evb_djvu::Document::open(&input).unwrap();
    let page = doc.page(1, |_| unreachable!()).unwrap();
    check(
        &render(page, &RenderOptions::default())
            .unwrap()
            .unwrap()
            .bytes,
    );
    for subsample in [1, 2, 4] {
        let options = ConversionOptions {
            subsample,
            ..compact()
        };
        let pdf = read(&convert(&input, &options, |_, _| true).unwrap().pdf);
        let streams = images(&pdf, 1);
        let mut pixels = vec![255; 384 * 384 * 3];
        let content = pdf.get_page_content(pdf.get_pages()[&1]);
        let commands = std::str::from_utf8(&content).unwrap();
        let draws = commands.lines().filter(|line| line.contains(" Do"));
        assert_eq!(draws.clone().count(), streams.len());
        for (image, draw) in streams.into_iter().zip(draws) {
            if image.dict.has(b"Filter")
                && image.dict.get(b"Filter").unwrap().as_name().unwrap() == b"DCTDecode"
            {
                let mut decoder = zune_jpeg::JpegDecoder::new(
                    zune_jpeg::zune_core::bytestream::ZCursor::new(&image.content),
                );
                pixels = decoder.decode().unwrap();
                continue;
            }
            let bits = jbig2_codec::decode_pdf_generic(&image.content, Default::default()).unwrap();
            let (w, h) = (bits.width as usize, bits.height as usize);
            let (mut left, mut top, mut ink) = (0, 0, [0; 3]);
            if let Some((transform, paint)) = draw.split_once(" cm ") {
                let values = |s: &str| {
                    s.split_ascii_whitespace()
                        .map(|n| n.parse::<f64>().unwrap())
                        .collect::<Vec<_>>()
                };
                let matrix = values(transform.strip_prefix("q ").unwrap());
                let color = values(paint.split_once(" rg ").unwrap().0);
                ink = std::array::from_fn(|i| (color[i] * 255.).round() as u8);
                left = (matrix[4] * 384.).round() as usize;
                top = 384 - h - (matrix[5] * 384.).round() as usize;
            }
            for y in 0..h {
                for x in 0..w {
                    if bits.rows[y * w.div_ceil(8) + x / 8] & (128 >> (x % 8)) != 0 {
                        let i = ((top + y) * 384 + left + x) * 3;
                        pixels[i..i + 3].copy_from_slice(&ink);
                    }
                }
            }
        }
        check(&pixels);
    }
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
            let encoded = jbig2_codec::encode_pdf_generic(jbig2_codec::Bilevel {
                width: original.width,
                height: original.height,
                rows: &original.data,
            })
            .unwrap();
            assert_eq!(image.content, encoded);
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
