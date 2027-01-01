use evb_djvu::{
    render, render_cancellable, Document, Error, Mode, PixelFormat, Rectangle, RenderOptions,
};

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
fn enlarged_rectangles_equal_the_full_page_render() {
    let mut doc = Document::open(PHOTO).unwrap();
    let page = doc.page(1, |_| unreachable!()).unwrap();
    // Larger in both directions, and larger in one only.
    for (width, height) in [(1973, 1807), (1973, 101), (101, 1807)] {
        let mut opts = RenderOptions {
            target_width: Some(width),
            target_height: Some(height),
            ..Default::default()
        };
        let full = render(page, &opts).unwrap().unwrap();
        for (x, y, w, h) in [
            (0, 0, 64, 64),
            (37, 29, 53, 41),
            (width - 33, 3, 33, 17),
            (width - 1, height - 1, 1, 1),
        ] {
            opts.rect = Some(Rectangle {
                x,
                y,
                width: w,
                height: h,
            });
            let crop = render(page, &opts).unwrap().unwrap();
            assert_eq!((crop.width, crop.height), (w, h));
            for (row, got) in crop.bytes.chunks_exact(w * 3).enumerate() {
                let start = ((y + row) * width + x) * 3;
                assert_eq!(got, &full.bytes[start..start + w * 3]);
            }
        }
    }
}

#[test]
fn an_enlarged_rectangle_can_be_stopped_while_its_page_is_decoded() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let mut doc = Document::open(PHOTO).unwrap();
    let page = doc.page(1, |_| unreachable!()).unwrap();
    let options = RenderOptions {
        target_width: Some(1973),
        target_height: Some(1807),
        rect: Some(Rectangle {
            x: 37,
            y: 29,
            width: 16,
            height: 256,
        }),
        ..Default::default()
    };
    // Four bands of rows ask a handful of times. The decoder asks far more
    // often, unless it runs where the question does not reach it.
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let stop = move || count.fetch_add(1, Ordering::Relaxed) >= 12;
    assert!(matches!(
        render_cancellable(page, &options, stop),
        Err(Error::Cancelled)
    ));
    assert!(render(page, &options).unwrap().is_some());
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

#[test]
fn reduced_previews_preserve_bitonal_coverage_and_bounded_grayscale_alignment() {
    let bitonal = include_bytes!("../../../tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu");
    let info_offset = bitonal.windows(4).position(|id| id == b"INFO").unwrap();
    for raw_rotation in [1u8, 6, 2, 5] {
        let mut input = bitonal.to_vec();
        input[info_offset + 8 + 9] = raw_rotation;
        let mut doc = Document::open(&input).unwrap();
        let page = doc.page(1, |_| unreachable!()).unwrap();
        let native = render(page, &Default::default()).unwrap().unwrap();
        let expected =
            scan_primitives::RgbImage::from_vec(native.width, native.height, native.bytes)
                .unwrap()
                .resample_to_dimensions(122, 122);
        let scaled = render(
            page,
            &RenderOptions {
                target_width: Some(122),
                target_height: Some(122),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            scaled.bytes,
            expected.data(),
            "rotation flag {raw_rotation}"
        );

        let crop = render(
            page,
            &RenderOptions {
                pixel_format: PixelFormat::Rgba,
                target_width: Some(122),
                target_height: Some(122),
                rect: Some(Rectangle {
                    x: 11,
                    y: 17,
                    width: 23,
                    height: 19,
                }),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
        for (index, rgba) in crop.bytes.chunks_exact(4).enumerate() {
            let start = ((index / 23 + 17) * 122 + index % 23 + 11) * 3;
            assert_eq!(&rgba[..3], &scaled.bytes[start..start + 3]);
            assert_eq!(rgba[3], 255);
        }
    }

    let huge = include_bytes!("../../../tests/fixtures/djvu/sources/huge-page.djvu");
    let mut doc = Document::open(huge).unwrap();
    let page = doc.page(1, |_| unreachable!()).unwrap();
    let preview = render(
        page,
        &RenderOptions {
            pixel_format: PixelFormat::Rgba,
            target_width: Some(390),
            target_height: Some(312),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!((preview.width, preview.height), (390, 312));
    assert_eq!(preview.bytes.len(), 390 * 312 * 4);
    let mut min_luma = u8::MAX;
    let mut max_luma = u8::MIN;
    for px in preview.bytes.chunks_exact(4) {
        assert_eq!(px[0], px[1]);
        assert_eq!(px[1], px[2]);
        assert_eq!(px[3], 255);
        min_luma = min_luma.min(px[0]);
        max_luma = max_luma.max(px[0]);
    }
    assert!(
        min_luma < 240 && max_luma > 248,
        "luma range {min_luma}..={max_luma}"
    );

    let crop = render(
        page,
        &RenderOptions {
            pixel_format: PixelFormat::Rgb,
            target_width: Some(390),
            target_height: Some(312),
            rect: Some(Rectangle {
                x: 20,
                y: 15,
                width: 40,
                height: 30,
            }),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    for (index, rgb) in crop.bytes.chunks_exact(3).enumerate() {
        let start = ((index / 40 + 15) * 390 + index % 40 + 20) * 4;
        assert_eq!(rgb, &preview.bytes[start..start + 3]);
    }

    let mut rotated_huge = huge.to_vec();
    let huge_info = rotated_huge
        .windows(4)
        .position(|id| id == b"INFO")
        .unwrap();
    rotated_huge[huge_info + 8 + 9] = 6; // 90 deg CCW
    let mut rdoc = Document::open(&rotated_huge).unwrap();
    let rpage = rdoc.page(1, |_| unreachable!()).unwrap();
    let rpreview = render(
        rpage,
        &RenderOptions {
            pixel_format: PixelFormat::Rgba,
            target_width: Some(312),
            target_height: Some(390),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    for uy in 0..390 {
        for ux in 0..312 {
            let rx = 390 - 1 - uy;
            let ry = ux;
            let got = &rpreview.bytes[(uy * 312 + ux) * 4..(uy * 312 + ux) * 4 + 4];
            let want = &preview.bytes[(ry * 390 + rx) * 4..(ry * 390 + rx) * 4 + 4];
            assert_eq!(got, want, "rotated preview mismatch at ({ux}, {uy})");
        }
    }
}

#[test]
fn downscaled_compound_mrc_preserves_ink_rotation_and_crop_alignment() {
    let info_offset = LAYERED.windows(4).position(|id| id == b"INFO").unwrap();
    for raw_rotation in [1u8, 6, 2, 5] {
        let mut input = LAYERED.to_vec();
        input[info_offset + 8 + 9] = raw_rotation;
        let mut doc = Document::open(&input).unwrap();
        let page = doc.page(1, |_| unreachable!()).unwrap();
        let full_w = if raw_rotation == 6 || raw_rotation == 5 {
            page.height() as usize
        } else {
            page.width() as usize
        };
        let full_h = if raw_rotation == 6 || raw_rotation == 5 {
            page.width() as usize
        } else {
            page.height() as usize
        };
        let tw = (full_w / 3).max(32);
        let th = (full_h / 3).max(32);
        let scaled = render(
            page,
            &RenderOptions {
                pixel_format: PixelFormat::Rgba,
                target_width: Some(tw),
                target_height: Some(th),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!((scaled.width, scaled.height), (tw, th));
        assert_eq!(scaled.bytes.len(), tw * th * 4);
        assert!(
            scaled
                .bytes
                .chunks_exact(4)
                .any(|px| px[0] < 120 && px[1] < 120 && px[2] < 120),
            "expected dark foreground ink in downscaled compound page for rotation {raw_rotation}"
        );
        assert!(
            scaled.bytes.chunks_exact(4).any(|px| px[0] > 180 || px[1] > 180 || px[2] > 180),
            "expected light background pixels in downscaled compound page for rotation {raw_rotation}"
        );

        let crop_rect = Rectangle {
            x: 3,
            y: 5,
            width: 17,
            height: 13,
        };
        let crop = render(
            page,
            &RenderOptions {
                pixel_format: PixelFormat::Rgb,
                target_width: Some(tw),
                target_height: Some(th),
                rect: Some(crop_rect),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
        for (index, rgb) in crop.bytes.chunks_exact(3).enumerate() {
            let uy = crop_rect.y + index / crop_rect.width;
            let ux = crop_rect.x + index % crop_rect.width;
            let start = (uy * tw + ux) * 4;
            assert_eq!(rgb, &scaled.bytes[start..start + 3]);
        }
    }
}

fn minimal_djvu(width: u16, height: u16, extra_chunk: Option<(&[u8; 4], &[u8])>) -> Vec<u8> {
    let mut info = Vec::with_capacity(10);
    info.extend_from_slice(&width.to_be_bytes());
    info.extend_from_slice(&height.to_be_bytes());
    info.extend_from_slice(&[26, 0]);
    info.extend_from_slice(&300u16.to_le_bytes());
    info.extend_from_slice(&[22, 1]);

    let mut form = b"DJVUINFO".to_vec();
    form.extend_from_slice(&(info.len() as u32).to_be_bytes());
    form.extend_from_slice(&info);
    if let Some((id, payload)) = extra_chunk {
        form.extend_from_slice(id);
        form.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        form.extend_from_slice(payload);
        if payload.len() % 2 != 0 {
            form.push(0);
        }
    }

    let mut file = b"AT&TFORM".to_vec();
    file.extend_from_slice(&(form.len() as u32).to_be_bytes());
    file.extend_from_slice(&form);
    file
}

#[test]
fn a_color_page_too_large_for_one_pixmap_is_drawn() {
    let input = minimal_djvu(10_000, 8_001, None);
    let mut doc = Document::open(&input).unwrap();
    let page = doc.page(1, |_| unreachable!()).unwrap();
    let whole = render(page, &RenderOptions::default()).unwrap().unwrap();
    assert_eq!((whole.width, whole.height), (10_000, 8_001));
    assert!(whole.bytes.iter().all(|&byte| byte == 255));
    // Its layers in one pixmap would be refused.
    let options = RenderOptions {
        mode: Mode::Foreground,
        ..Default::default()
    };
    assert!(!matches!(render(page, &options), Ok(Some(_))));
}

#[test]
fn djvu_jpeg_layers_reject_zero_height_dnl_and_oversized_headers() {
    // Minimal 3-component baseline JPEG with SOF0 height = 0 (DNL) and width = 16384.
    let dnl_jpeg: &[u8] = &[
        0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x00, 0x40, 0x00, 0x03, 0x01, 0x11, 0x00,
        0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x00,
        0x03, 0x00, 0x00, 0x3F, 0x00, 0x00, 0xFF, 0xD9,
    ];
    // Minimal 3-component baseline JPEG with 10000x10000 (> Pixmap::MAX_PIXELS).
    let oversized_jpeg: &[u8] = &[
        0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x27, 0x10, 0x27, 0x10, 0x03, 0x01, 0x11, 0x00,
        0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x00,
        0x03, 0x00, 0x00, 0x3F, 0x00, 0x00, 0xFF, 0xD9,
    ];

    for (chunk_id, mode, jpeg) in [
        (b"FGjp", Mode::Foreground, dnl_jpeg),
        (b"BGjp", Mode::Color, dnl_jpeg),
        (b"BGjp", Mode::Color, oversized_jpeg),
    ] {
        let input = minimal_djvu(16, 16, Some((chunk_id, jpeg)));
        let mut doc = Document::open(&input).unwrap();
        let page = doc.page(1, |_| unreachable!()).unwrap();
        let err = render(
            page,
            &RenderOptions {
                mode,
                ..Default::default()
            },
        )
        .err()
        .unwrap();
        assert!(
            matches!(err, Error::Invalid(msg) if msg.contains("dimensions exceed limit")),
            "expected limit error for {:?}/{:?}, got: {err:?}",
            std::str::from_utf8(chunk_id),
            mode,
        );
    }
}
