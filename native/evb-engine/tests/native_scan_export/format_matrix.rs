//! Generate one heterogeneous BigTIFF, then read the two exported generations
//! independently. One image per page, including pages made of many JPEG tiles.
use super::*;
use tiff::{
    encoder::{Rational, TiffEncoder},
    tags::Tag,
};

#[derive(Clone, Copy)]
enum Storage {
    Strip,
    Planes,
    Tiles,
}

struct Page {
    size: (u32, u32),
    bits: u16,
    photo: u16,
    compression: u16,
    orientation: u16,
    storage: Storage,
    reversed: bool,
    chunks: Vec<Vec<u8>>,
    // Expected top-down samples, with zero padding and 16-bit words in network order.
    samples: Vec<u8>,
}

impl Page {
    fn gray(size: (u32, u32), bits: u16, samples: Vec<u8>) -> Self {
        Self {
            size,
            bits,
            photo: 1,
            compression: 1,
            orientation: 1,
            storage: Storage::Strip,
            reversed: false,
            chunks: vec![samples.clone()],
            samples,
        }
    }

    fn channels(&self) -> u16 {
        match self.photo {
            2 | 6 => 3,
            5 => 4,
            _ => 1,
        }
    }

    fn verify(&self, bytes: &[u8], frame: &Frame, number: usize) -> Vec<u8> {
        let (w, h) = self.size;
        let (w, h) = if self.orientation > 4 { (h, w) } else { (w, h) };
        let (bits, channels) = if matches!(self.photo, 3 | 5) {
            // PDF Indexed and DeviceCMYK are drawn at the source grid in RGB.
            (8, 3)
        } else {
            (u32::from(self.bits), u32::from(self.channels()))
        };
        let mut actual = Vec::new();
        assert_frame(bytes, frame, w, h, bits, channels, 72., |_, row| {
            actual.extend_from_slice(row)
        });
        if self.photo == 5 {
            // Different renderers use different ink profiles. Verify all four
            // ink patches, then require the exact RGB values on the second trip.
            let colors: Vec<_> = actual.chunks_exact(3).take(4).collect();
            assert_eq!(
                colors
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len(),
                4
            );
            for (i, pixel) in actual.chunks_exact(3).enumerate() {
                assert_eq!(pixel, colors[i % 4], "CMYK pixel {i}");
            }
        } else {
            assert_eq!(
                actual, self.samples,
                "page {number}, compression {}, orientation {}",
                self.compression, self.orientation
            );
        }
        actual
    }
}

// Each directory owns its chunks. Nothing here uses the Combine decoder or the export writer.
fn book(pages: &[Page]) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = TiffEncoder::new_big(Cursor::new(&mut bytes)).unwrap();
        for page in pages {
            let mut d = encoder.image_directory().unwrap();
            let mut offsets = Vec::new();
            let mut counts = Vec::new();
            for chunk in &page.chunks {
                let mut stored = chunk.clone();
                if page.reversed {
                    stored.iter_mut().for_each(|b| *b = b.reverse_bits());
                }
                offsets.push(d.write_data(stored.as_slice()).unwrap());
                counts.push(stored.len() as u64);
            }
            let channels = page.channels();
            d.write_tag(Tag::ImageWidth, page.size.0).unwrap();
            d.write_tag(Tag::ImageLength, page.size.1).unwrap();
            d.write_tag(
                Tag::BitsPerSample,
                vec![page.bits; usize::from(channels)].as_slice(),
            )
            .unwrap();
            d.write_tag(Tag::Compression, page.compression).unwrap();
            d.write_tag(Tag::PhotometricInterpretation, page.photo)
                .unwrap();
            d.write_tag(Tag::SamplesPerPixel, channels).unwrap();
            d.write_tag(Tag::FillOrder, if page.reversed { 2u16 } else { 1 })
                .unwrap();
            d.write_tag(
                Tag::PlanarConfiguration,
                if matches!(page.storage, Storage::Planes) {
                    2u16
                } else {
                    1
                },
            )
            .unwrap();
            d.write_tag(Tag::Orientation, page.orientation).unwrap();
            d.write_tag(Tag::ResolutionUnit, 2u16).unwrap();
            for tag in [Tag::XResolution, Tag::YResolution] {
                d.write_tag(tag, Rational { n: 72, d: 1 }).unwrap();
            }
            if page.photo == 3 {
                let map: Vec<u16> = (0..3)
                    .flat_map(|channel| PALETTE.map(|rgb| u16::from(rgb[channel]) * 257))
                    .collect();
                d.write_tag(Tag::ColorMap, map.as_slice()).unwrap();
            }
            if matches!(page.storage, Storage::Tiles) {
                d.write_tag(Tag::TileWidth, 16u32).unwrap();
                d.write_tag(Tag::TileLength, 16u32).unwrap();
                d.write_tag(Tag::TileOffsets, offsets.as_slice()).unwrap();
                d.write_tag(Tag::TileByteCounts, counts.as_slice()).unwrap();
            } else {
                d.write_tag(Tag::RowsPerStrip, page.size.1).unwrap();
                d.write_tag(Tag::StripOffsets, offsets.as_slice()).unwrap();
                d.write_tag(Tag::StripByteCounts, counts.as_slice())
                    .unwrap();
            }
            d.finish().unwrap();
        }
    }
    bytes
}

const PALETTE: [[u8; 3]; 4] = [[16, 32, 48], [255, 0, 0], [0, 128, 64], [250, 250, 250]];

fn pages() -> Vec<Page> {
    let mut pages = Vec::new();
    // The reflected orientations are easy to confuse with a rotation.
    for (i, order) in [
        [1, 2, 3, 4, 5, 6],
        [3, 2, 1, 6, 5, 4],
        [6, 5, 4, 3, 2, 1],
        [4, 5, 6, 1, 2, 3],
        [1, 4, 2, 5, 3, 6],
        [4, 1, 5, 2, 6, 3],
        [6, 3, 5, 2, 4, 1],
        [3, 6, 2, 5, 1, 4],
    ]
    .into_iter()
    .enumerate()
    {
        pages.push(Page {
            orientation: i as u16 + 1,
            samples: order.to_vec(),
            ..Page::gray((3, 2), 8, (1..=6).collect())
        });
    }
    // White run 4 (1011), black run 4 (011), with an EOL for Group 3.
    // Pad the final Huffman code for readers with word-sized lookahead.
    let mut mh = vec![0xb6; 16];
    mh.extend([0, 0]);
    let mut g3 = [0, 0x1b, 0x60].repeat(16);
    g3.extend([0, 0x10, 1].repeat(3)); // Six EOLs mark the end of the fax.
    for (compression, data) in [
        (2, mh),
        (3, g3),
        (
            4,
            evb_image_codecs::bilevel::encode_ccitt_g4(&[0x0f; 16], 8, 16).unwrap(),
        ),
    ] {
        pages.push(Page {
            photo: 0,
            compression,
            chunks: vec![data],
            ..Page::gray((8, 16), 1, vec![0xf0; 16])
        });
    }
    pages.push(Page::gray((16, 16), 2, vec![0x1b; 64]));
    pages.push(Page::gray((16, 16), 4, [0x12, 0xe7].repeat(64)));
    pages.push(Page {
        photo: 3,
        samples: PALETTE.concat().repeat(64),
        ..Page::gray((16, 16), 2, vec![0x1b; 64])
    });
    let ink = [0, 0, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 0, 0, 0, 255];
    pages.push(Page {
        photo: 5,
        ..Page::gray((16, 16), 8, ink.repeat(64))
    });
    for channels in [1, 3] {
        let words: Vec<_> = (0..16 * 16 * channels)
            .map(|i| (i as u16).wrapping_mul(137))
            .collect();
        let source: Vec<_> = words.iter().flat_map(|v| v.to_ne_bytes()).collect();
        let samples = words.iter().flat_map(|v| v.to_be_bytes()).collect();
        pages.push(Page {
            photo: if channels == 1 { 1 } else { 2 },
            compression: 5,
            chunks: vec![lzw(&source)],
            ..Page::gray((16, 16), 16, samples)
        });
    }
    let planes: Vec<_> = (0..3).map(|i| gray(16, 16, i)).collect();
    let rgb: Vec<_> = (0..256)
        .flat_map(|i| planes.iter().map(move |p| p[i]))
        .collect();
    pages.push(Page {
        photo: 2,
        storage: Storage::Planes,
        reversed: true,
        chunks: planes,
        ..Page::gray((16, 16), 8, rgb)
    });
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 90)
        .encode(&gray(16, 16, 3), 16, 16, jpeg_encoder::ColorType::Luma)
        .unwrap();
    let decoded = evb_image_codecs::pdf_image_samples::decode_dct(&jpeg, 16, 16, 1, 256)
        .unwrap()
        .unwrap()
        .data;
    // A single tiled JPEG must still be cropped, unlike a single strip.
    let cropped = decoded
        .chunks_exact(16)
        .take(11)
        .flat_map(|r| r[..13].iter().copied())
        .collect();
    pages.push(Page {
        compression: 7,
        storage: Storage::Tiles,
        chunks: vec![jpeg.clone()],
        ..Page::gray((13, 11), 8, cropped)
    });
    pages.push(Page {
        compression: 7,
        chunks: vec![jpeg],
        ..Page::gray((16, 16), 8, decoded)
    });
    for compression in [1, 5, 8, 32946, 32773, 7] {
        // Four independently stored tiles. Only 3 columns and 7 rows of the
        // bottom-right tile are visible. Padding must never reach the page.
        let mut chunks = Vec::new();
        let mut tiles = Vec::new();
        for i in 0..4 {
            let mut tile = gray(16, 16 * 3, i);
            let data = match compression {
                1 => tile.clone(),
                5 => lzw(&tile),
                8 | 32946 => deflate_rows(16, |y| tile[y * 48..(y + 1) * 48].to_vec()),
                32773 => tile
                    .chunks_exact(48)
                    .flat_map(|r| std::iter::once(47).chain(r.iter().copied()))
                    .collect(),
                7 => {
                    let mut jpeg = Vec::new();
                    jpeg_encoder::Encoder::new(&mut jpeg, 90)
                        .encode(&tile, 16, 16, jpeg_encoder::ColorType::Rgb)
                        .unwrap();
                    tile = evb_image_codecs::pdf_image_samples::decode_dct(&jpeg, 16, 16, 3, 256)
                        .unwrap()
                        .unwrap()
                        .data;
                    jpeg
                }
                _ => unreachable!(),
            };
            tiles.push(tile);
            chunks.push(data);
        }
        let mut samples = Vec::new();
        for y in 0..23 {
            for x in 0..19 {
                let tile = &tiles[y / 16 * 2 + x / 16];
                let start = (y % 16 * 16 + x % 16) * 3;
                samples.extend_from_slice(&tile[start..start + 3]);
            }
        }
        pages.push(Page {
            photo: if compression == 7 { 6 } else { 2 },
            compression,
            storage: Storage::Tiles,
            reversed: compression != 7,
            chunks,
            ..Page::gray((19, 23), 8, samples)
        });
    }
    pages
}

#[test]
fn bigtiff_formats_survive_combine_export_and_a_second_trip() {
    let dir = Scratch::new();
    let cases = pages();
    let mut input = book(&cases);
    let mut first = Vec::new();
    for pass in 0..2 {
        let tiff = save(&dir.0, &format!("input-{pass}.tif"), &input);
        let pdf = combine(
            &dir.0,
            &format!("combine-{pass}"),
            &[tiff],
            cases.len() as u64,
        );
        let file = save(&dir.0, &format!("scans-{pass}.pdf"), &pdf);
        if pass == 0 {
            let (bytes, report) = job(
                &dir.0,
                "separate",
                std::slice::from_ref(&file),
                "image-export",
                json!({"source":"pdf","format":"tiff","desktop":true}),
            );
            let files = report["files"].as_array().unwrap();
            assert_eq!(files.len(), cases.len());
            for (i, (item, case)) in files.iter().zip(&cases).enumerate() {
                let at = item["offset"].as_u64().unwrap() as usize;
                let len = item["length"].as_u64().unwrap() as usize;
                let separate = &bytes[at..at + len];
                let frames = frames(separate);
                assert_eq!(frames.len(), 1);
                first.push(case.verify(separate, &frames[0], i + 1));
            }
        }
        input = export(&dir.0, &format!("export-{pass}"), &file, "multipage-tiff");
        let output = frames(&input);
        assert_eq!(output.len(), cases.len());
        for (i, (case, frame)) in cases.iter().zip(&output).enumerate() {
            let samples = case.verify(&input, frame, i + 1);
            assert_eq!(samples, first[i], "pass {pass}, page {}", i + 1);
        }
    }
}

#[test]
fn damaged_last_jpeg_tile_identifies_the_right_book_and_page_without_output() {
    let dir = Scratch::new();
    let mut cases = pages();
    let good = save(&dir.0, "first.tif", &book(&cases[..1]));
    let last = cases.last_mut().unwrap().chunks.last_mut().unwrap();
    last.truncate(12);
    let damaged = book(&cases);
    let bad = save(&dir.0, "second.tif", &damaged);
    let result = event(
        &dir.0,
        "damaged",
        &[good, bad.clone()],
        "images-to-pdf",
        json!({"names":["first.tif", "second.tif"]}),
        2048,
    );
    assert_eq!(result["type"], "error", "{result}");
    let failure: Value = serde_json::from_str(
        result["message"]
            .as_str()
            .unwrap()
            .strip_prefix("EVB_COMBINE_INPUT\n")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(failure["input"], 1);
    assert_eq!(failure["name"], "second.tif");
    assert_eq!(failure["page"], cases.len());
    assert_eq!(fs::read(bad).unwrap(), damaged);
    assert!(!fs::read_dir(dir.0.join("damaged")).unwrap().any(|e| e
        .unwrap()
        .path()
        .join("output")
        .exists()));
}

#[test]
fn damaged_scan_export_names_the_source_page_in_a_selection() {
    let dir = Scratch::new();
    let cases = [
        Page::gray((16, 16), 8, gray(16, 16, 1)),
        Page::gray((16, 16), 8, gray(16, 16, 2)),
    ];
    let tiff = save(&dir.0, "source.tif", &book(&cases));
    let mut pdf = combine(&dir.0, "two-pages", &[tiff], 2);
    // Damage the compressed data itself. A reader can recover a bad zlib header
    // when the following Deflate stream is intact. Keep all PDF offsets fixed.
    let image = b"/Subtype /Image";
    let start = pdf.windows(image.len()).rposition(|b| b == image).unwrap();
    let stream = b"\nstream\n";
    let at = start
        + pdf[start..]
            .windows(stream.len())
            .position(|b| b == stream)
            .unwrap()
        + stream.len();
    assert!(pdf[start..at].windows(12).any(|w| w == b"/FlateDecode"));
    pdf[at + 2] |= 0b110; // Reserved block type in the first Deflate block.
    let input = save(&dir.0, "damaged.pdf", &pdf);
    let result = event(
        &dir.0,
        "selected",
        &[input],
        "image-export",
        json!({"source":"pdf","format":"multipage-tiff","desktop":true,"pageNumbers":[2]}),
        2048,
    );
    assert_eq!(result["type"], "error", "{result}");
    assert!(
        result["message"].as_str().unwrap().starts_with("Page 2: "),
        "{result}"
    );
    assert!(!fs::read_dir(dir.0.join("selected")).unwrap().any(|e| e
        .unwrap()
        .path()
        .join("output")
        .exists()));
}

#[test]
fn transparent_tiff_is_one_painted_picture_and_exports_against_white() {
    use tiff::{encoder::colortype::RGBA8, tags::ResolutionUnit};
    let dir = Scratch::new();
    let mut bytes = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut bytes).unwrap();
    let mut image = encoder.new_image::<RGBA8>(100, 100).unwrap();
    image
        .encoder()
        .write_tag(Tag::ExtraSamples, &[2u16][..])
        .unwrap();
    image.resolution(ResolutionUnit::Inch, Rational { n: 300, d: 1 });
    let row = [[255, 0, 0, 255].repeat(50), [0, 0, 255, 0].repeat(50)].concat();
    image.write_data(&row.repeat(100)).unwrap();
    let input = save(&dir.0, "alpha.tif", bytes.get_ref());
    let (pdf, report) = job(
        &dir.0,
        "mask",
        &[input],
        "images-to-pdf",
        json!({"names":["alpha.tif"]}),
    );
    assert_eq!(report["pageCount"], 1);
    let objects = String::from_utf8_lossy(&pdf);
    assert_eq!(objects.matches("/Im1 Do").count(), 1);
    assert!(objects.contains("/SMask "));
    let file = save(&dir.0, "alpha.pdf", &pdf);
    let output = export(&dir.0, "paper", &file, "tiff");
    let pages = frames(&output);
    assert_eq!(pages.len(), 1);
    let expected = [[255, 0, 0].repeat(50), [255, 255, 255].repeat(50)].concat();
    assert_frame(&output, &pages[0], 100, 100, 8, 3, 300., |_, row| {
        assert_eq!(row, expected.as_slice())
    });
    let flat = save(&dir.0, "paper.tif", &output);
    combine(&dir.0, "opaque", &[flat], 1);
}
