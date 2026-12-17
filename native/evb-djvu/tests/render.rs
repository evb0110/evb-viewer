use evb_djvu::{render, Document, Error, Mode, PixelFormat, Rectangle, RenderOptions};

const LAYERED: &[u8] = include_bytes!("../../../tests/fixtures/djvu/sources/layered.djvu");
const PHOTO: &[u8] = include_bytes!("../../../tests/fixtures/djvu/sources/photo-art.djvu");

#[test]
fn scaled_crop_is_the_same_upright_region_in_rgb_and_rgba() {
    let mut doc = Document::open(PHOTO).unwrap();
    let page = doc.page(1, |_| unreachable!()).unwrap();
    for (width, height) in [(192, 144), (700, 600)] {
        let mut opts = RenderOptions {
            target_width: Some(width),
            target_height: Some(height),
            ..Default::default()
        };
        let full = render(page, &opts).unwrap().unwrap();
        opts.pixel_format = PixelFormat::Rgba;
        opts.rect = Some(Rectangle {
            x: 5,
            y: 7,
            width: 13,
            height: 9,
        });
        let crop = render(page, &opts).unwrap().unwrap();
        for (index, rgba) in crop.bytes.chunks_exact(4).enumerate() {
            let start = ((index / 13 + 7) * width + index % 13 + 5) * 3;
            assert_eq!(&rgba[..3], &full.bytes[start..start + 3]);
            assert_eq!(rgba[3], 255);
        }
        opts.rect = Some(Rectangle {
            x: width - 1,
            y: 0,
            width: 2,
            height: 1,
        });
        assert!(render(page, &opts).is_err());
    }
}

#[test]
fn mask_bits_are_msb_first_and_aligned_to_the_color_raster() {
    let mut doc = Document::open(LAYERED).unwrap();
    let page = doc.page(1, |_| unreachable!()).unwrap();
    let mask = render(
        page,
        &RenderOptions {
            mode: Mode::Mask,
            pixel_format: PixelFormat::Pbm,
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    let bg = render(
        page,
        &RenderOptions {
            mode: Mode::Background,
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    let full = render(page, &Default::default()).unwrap().unwrap();
    let mut ink = 0;
    for (i, (color, background)) in full
        .bytes
        .chunks_exact(3)
        .zip(bg.bytes.chunks_exact(3))
        .enumerate()
    {
        if mask.bytes[i / 8] & (128 >> (i % 8)) != 0 {
            ink += 1;
            assert!(color.iter().all(|&c| c < 100));
        } else {
            assert_eq!(color, background);
        }
    }
    assert!(ink > 0);
    let mut doc = Document::open(PHOTO).unwrap();
    let page = doc.page(1, |_| unreachable!()).unwrap();
    assert!(render(
        page,
        &RenderOptions {
            mode: Mode::Mask,
            ..Default::default()
        }
    )
    .unwrap()
    .is_none());
}

#[test]
fn indirect_index_needs_only_the_requested_page() {
    let mut doc = Document::open(include_bytes!(
        "../../../tests/fixtures/djvu/sources/indirect/index.djvu"
    ))
    .unwrap();
    let page = doc
        .page(1, |id| {
            assert_eq!(id, "low-dpi.djvu");
            Ok(
                include_bytes!("../../../tests/fixtures/djvu/sources/indirect/low-dpi.djvu")
                    .to_vec(),
            )
        })
        .unwrap();
    assert_eq!(page.dpi(), 72);
    assert!(
        matches!(doc.page(2,|id|Err(Error::Missing(id.to_owned()))), Err(Error::Missing(id)) if id=="high-dpi.djvu")
    );
}

#[test]
fn rotated_layers_remain_aligned_with_the_upright_page() {
    for rotation in [2, 5, 6] {
        let mut input = LAYERED.to_vec();
        let info = input.windows(4).position(|id| id == b"INFO").unwrap();
        input[info + 8 + 9] = rotation;
        let mut doc = Document::open(&input).unwrap();
        let page = doc.page(1, |_| unreachable!()).unwrap();
        let layer = |mode| {
            render(
                page,
                &RenderOptions {
                    mode,
                    ..Default::default()
                },
            )
            .unwrap()
            .unwrap()
        };
        let full = layer(Mode::Color);
        let mask = layer(Mode::Mask);
        let bg = layer(Mode::Background);
        assert_eq!(
            (full.width, full.height),
            if rotation == 2 {
                (page.width() as usize, page.height() as usize)
            } else {
                (page.height() as usize, page.width() as usize)
            }
        );
        for ((color, background), ink) in full
            .bytes
            .chunks_exact(3)
            .zip(bg.bytes.chunks_exact(3))
            .zip(mask.bytes.chunks_exact(3))
        {
            if ink[0] == 0 {
                assert!(color.iter().all(|&c| c < 100));
            } else {
                assert_eq!(color, background);
            }
        }
    }
}
