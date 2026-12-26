use crc32fast::Hasher;
use evb_raster_io::{
    decode_png, decode_png_composited_rgb, decode_png_gray, encode_png, encode_png_fast,
    png_may_have_chroma, read_png_dimensions, read_png_metadata, read_png_passthrough,
    write_png_with_dpi, DecodeLimits, PassthroughLimits, PixelBuffer, PngColorType, PngDensity,
    PngTransparencyKey, RasterError,
};
use flate2::{write::ZlibEncoder, Compression};
use std::io::Write;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
const PASSTHROUGH: PassthroughLimits = PassthroughLimits {
    max_pixels: 1_000_000,
    max_dimension: 1_000,
    max_icc_profile_bytes: 1024 * 1024,
};
const DECODE: DecodeLimits = DecodeLimits {
    max_pixels: 1_000_000,
    max_dimension: 1_000,
    max_compressed_bytes: 1024 * 1024,
};
const RGB: &[u8] = &[
    10, 20, 30, 40, 50, 60, 70, 80, 90, 15, 25, 35, 45, 55, 65, 75, 85, 95,
];

#[test]
fn passthrough_preserves_compressed_data_and_metadata_without_decoding() {
    let multi = fixture("multi-idat.png");
    let png = read_png_passthrough(multi.as_slice(), PASSTHROUGH).unwrap();
    assert_eq!(
        (png.width, png.height, png.color_type),
        (3, 2, PngColorType::Rgb8)
    );
    assert_eq!(png.idat, source_idat(&multi));
    assert_eq!(
        read_png_passthrough(fixture("phys.png").as_slice(), PASSTHROUGH)
            .unwrap()
            .density,
        Some(PngDensity {
            x_dpi: 300,
            y_dpi: 300
        })
    );
    assert_eq!(
        read_png_passthrough(fixture("iccp.png").as_slice(), PASSTHROUGH)
            .unwrap()
            .icc_profile
            .unwrap(),
        fixture("iccp-profile.bin")
    );

    let corrupt = fixture("corrupt-crc.png");
    assert!(read_png_passthrough(corrupt.as_slice(), PASSTHROUGH).is_err());
    assert!(decode_png(corrupt.as_slice(), DECODE).is_err());
    assert_eq!(
        read_png_passthrough(fixture("rgba8.png").as_slice(), PASSTHROUGH)
            .unwrap()
            .color_type,
        PngColorType::Rgba8
    );
}

#[test]
fn metadata_reader_preserves_metadata_without_retaining_idat_bytes() {
    let metadata = read_png_metadata(fixture("rgba8.png").as_slice(), PASSTHROUGH).unwrap();
    assert_eq!(
        (metadata.width, metadata.height, metadata.color_type),
        (2, 2, PngColorType::Rgba8)
    );
    assert_eq!(
        read_png_metadata(fixture("phys.png").as_slice(), PASSTHROUGH)
            .unwrap()
            .density,
        Some(PngDensity {
            x_dpi: 300,
            y_dpi: 300
        })
    );
    assert_eq!(
        read_png_metadata(fixture("iccp.png").as_slice(), PASSTHROUGH)
            .unwrap()
            .icc_profile
            .unwrap(),
        fixture("iccp-profile.bin")
    );
}

#[test]
fn metadata_and_passthrough_reject_oversized_dimensions() {
    let oversized = fixture("oversized-dimensions.png");
    let limits = PassthroughLimits {
        max_pixels: u64::MAX,
        ..PASSTHROUGH
    };

    assert!(matches!(
        read_png_metadata(oversized.as_slice(), limits),
        Err(RasterError::TooLarge(_))
    ));
    assert!(matches!(
        read_png_passthrough(oversized.as_slice(), limits),
        Err(RasterError::TooLarge(_))
    ));
}

#[test]
fn composites_alpha_png_onto_white_and_preserves_requested_dpi() {
    let rgba = decode_png_composited_rgb(fixture("rgba8.png").as_slice(), DECODE).unwrap();
    assert_eq!(
        rgba.data(),
        &[255, 255, 255, 40, 50, 60, 182, 186, 190, 190, 181, 186,]
    );

    let encoded = write_png_with_dpi(
        Vec::new(),
        PixelBuffer::Rgb {
            width: 2,
            height: 1,
            stride: 6,
            data: &[1, 2, 3, 4, 5, 6],
        },
        300,
    )
    .unwrap();
    assert_eq!(
        read_png_passthrough(encoded.as_slice(), PASSTHROUGH)
            .unwrap()
            .density,
        Some(PngDensity {
            x_dpi: 300,
            y_dpi: 300
        })
    );
}

#[test]
fn passthrough_rejects_bad_crc_on_every_trusted_chunk_kind() {
    for (fixture_name, chunk_kind) in [
        ("rgb8.png", *b"IHDR"),
        ("multi-idat.png", *b"IDAT"),
        ("phys.png", *b"pHYs"),
        ("rgb8.png", *b"IEND"),
    ] {
        let corrupt = corrupt_chunk_crc(fixture(fixture_name), chunk_kind);
        let error = read_png_passthrough(corrupt.as_slice(), PASSTHROUGH).unwrap_err();
        assert!(
            error.to_string().contains("CRC mismatch"),
            "{fixture_name} {}: {error}",
            String::from_utf8_lossy(&chunk_kind)
        );
    }
}

#[test]
fn decode_matches_scan_cleanup_luma_alpha_and_filter_behavior() {
    let gray = decode_png(fixture("gray8.png").as_slice(), DECODE).unwrap();
    assert_eq!(gray.gray.data(), &[0, 30, 255, 80, 120, 200]);
    assert_eq!(
        gray.rgb.data(),
        &[0, 0, 0, 30, 30, 30, 255, 255, 255, 80, 80, 80, 120, 120, 120, 200, 200, 200]
    );
    let rgb = decode_png(fixture("rgb8.png").as_slice(), DECODE).unwrap();
    assert_eq!(rgb.gray.data(), &[18, 48, 78, 23, 53, 83]);
    assert_eq!(rgb.rgb.data(), RGB);
    let gray_alpha = decode_png(fixture("gray-alpha8.png").as_slice(), DECODE).unwrap();
    assert_eq!(gray_alpha.gray.data(), &[12, 200, 64, 128]);
    assert_eq!(
        gray_alpha.rgb.data(),
        &[12, 12, 12, 200, 200, 200, 64, 64, 64, 128, 128, 128]
    );
    let rgba = decode_png(fixture("rgba8.png").as_slice(), DECODE).unwrap();
    assert_eq!(rgba.gray.data(), &[68, 48, 78, 117]);
    assert_eq!(
        rgba.rgb.data(),
        &[200, 10, 20, 40, 50, 60, 70, 80, 90, 128, 110, 120]
    );
    for filter in 0..=4 {
        assert!(read_png_passthrough(
            fixture(&format!("filter-{filter}.png")).as_slice(),
            PASSTHROUGH
        )
        .is_ok());
        let decoded =
            decode_png(fixture(&format!("filter-{filter}.png")).as_slice(), DECODE).unwrap();
        assert_eq!(decoded.rgb.data(), RGB, "filter {filter}");
        assert_eq!(decoded.gray.data(), &[18, 48, 78, 23, 53, 83]);
    }
}

#[test]
fn decodes_standard_png_variants_into_the_existing_eight_bit_contract() {
    let indexed = encode_variant(
        3,
        1,
        png::ColorType::Indexed,
        png::BitDepth::Two,
        Some(&[10, 20, 30, 200, 210, 220, 40, 50, 60]),
        Some(&[255, 0, 255]),
        &[0b0001_1000],
    );
    assert_eq!(
        decode_png(&indexed[..], DECODE).unwrap().rgb.data(),
        &[10, 20, 30, 200, 210, 220, 40, 50, 60]
    );
    assert_eq!(
        decode_png_composited_rgb(&indexed[..], DECODE)
            .unwrap()
            .data(),
        &[10, 20, 30, 255, 255, 255, 40, 50, 60]
    );

    let gray = encode_variant(
        5,
        1,
        png::ColorType::Grayscale,
        png::BitDepth::One,
        None,
        None,
        &[0b0111_0000],
    );
    assert_eq!(
        decode_png(&gray[..], DECODE).unwrap().gray.data(),
        &[0, 255, 255, 255, 0]
    );

    let rgb16 = encode_variant(
        2,
        1,
        png::ColorType::Rgb,
        png::BitDepth::Sixteen,
        None,
        None,
        &[
            0x12, 0x34, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd,
        ],
    );
    assert_eq!(
        decode_png(&rgb16[..], DECODE).unwrap().rgb.data(),
        &[0x12, 0xab, 0xef, 0x23, 0x67, 0xab]
    );

    let adam7_pixels = (0..60)
        .map(|value| ((value * 7 + 10) % 251) as u8)
        .collect::<Vec<_>>();
    let adam7 = make_adam7_png(5, 4, &adam7_pixels, None);
    assert_eq!(
        decode_png(&adam7[..], DECODE).unwrap().rgb.data(),
        adam7_pixels
    );
}

#[test]
fn admits_an_incompressible_interlaced_png_by_its_pass_layout() {
    // Adam7 stores more filter bytes than a noninterlaced image, so noise that
    // does not compress exceeds a bound sized for noninterlaced rows.
    let mut state = 0x2545_f491_u32;
    let pixels = (0..256 * 768 * 3)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect::<Vec<_>>();
    let png = make_adam7_png(256, 768, &pixels, None);
    let metadata = read_png_metadata(png.as_slice(), PASSTHROUGH).unwrap();
    assert_eq!((metadata.width, metadata.height), (256, 768));
    assert_eq!(
        decode_png(png.as_slice(), DECODE).unwrap().rgb.data(),
        pixels
    );
}

#[test]
fn composites_keyed_interlaced_rgb_onto_white() {
    // The black pixel matches the key, so it is transparent and paints white.
    let pixels = [0, 0, 0, 1, 2, 3];
    let keyed = make_adam7_png(2, 1, &pixels, Some(&[0, 0, 0, 0, 0, 0]));
    assert_eq!(
        decode_png_composited_rgb(&keyed[..], DECODE)
            .unwrap()
            .data(),
        &[255, 255, 255, 1, 2, 3]
    );
}

#[test]
fn composites_sixteen_bit_keys_at_full_sample_depth() {
    // A key above 255 is legal and must match all 16 bits. The control has the
    // same samples without tRNS, so only the keyed sample may turn white.
    let gray_samples = [0x12, 0x34, 0x56, 0x78];
    let gray_keyed = encode_variant(
        2,
        1,
        png::ColorType::Grayscale,
        png::BitDepth::Sixteen,
        None,
        Some(&[0x12, 0x34]),
        &gray_samples,
    );
    let gray_control = encode_variant(
        2,
        1,
        png::ColorType::Grayscale,
        png::BitDepth::Sixteen,
        None,
        None,
        &gray_samples,
    );
    let control = decode_png_composited_rgb(&gray_control[..], DECODE).unwrap();
    let keyed = decode_png_composited_rgb(&gray_keyed[..], DECODE).unwrap();
    assert_eq!(
        keyed.data(),
        &[
            255,
            255,
            255,
            control.data()[3],
            control.data()[4],
            control.data()[5]
        ]
    );

    // Only the low byte differs from the key, so the pixel stays colored.
    let rgb_samples = [0x12, 0x34, 0, 0, 0, 0, 0x12, 0x35, 0, 0, 0, 0];
    let rgb_keyed = encode_variant(
        2,
        1,
        png::ColorType::Rgb,
        png::BitDepth::Sixteen,
        None,
        Some(&[0x12, 0x34, 0, 0, 0, 0]),
        &rgb_samples,
    );
    let rgb_control = encode_variant(
        2,
        1,
        png::ColorType::Rgb,
        png::BitDepth::Sixteen,
        None,
        None,
        &rgb_samples,
    );
    assert_eq!(
        decode_png_composited_rgb(&rgb_keyed[..], DECODE)
            .unwrap()
            .data(),
        &[255, 255, 255, 0x12, 0, 0]
    );
    assert_eq!(
        decode_png_composited_rgb(&rgb_control[..], DECODE)
            .unwrap()
            .data(),
        &[0x12, 0, 0, 0x12, 0, 0]
    );
}

#[test]
fn expanded_decode_paints_keyed_samples_white_on_every_gray_and_rgb_path() {
    // Interlaced keyed RGB: the black pixel matches the key and must be white
    // in the RGB plane and the gray plane, as the ordinary path already does.
    let keyed = make_adam7_png(2, 1, &[0, 0, 0, 1, 2, 3], Some(&[0, 0, 0, 0, 0, 0]));
    let decoded = decode_png(&keyed[..], DECODE).unwrap();
    assert_eq!(decoded.rgb.data(), &[255, 255, 255, 1, 2, 3]);
    assert_eq!(decoded.gray.data(), &[255, 2]);
    assert_eq!(
        decode_png_gray(&keyed[..], DECODE).unwrap().data(),
        decoded.gray.data()
    );

    // The same keyed RGB without interlacing takes the ordinary row path.
    let keyed = encode_variant(
        2,
        1,
        png::ColorType::Rgb,
        png::BitDepth::Eight,
        None,
        Some(&[0, 0, 0, 0, 0, 0]),
        &[0, 0, 0, 1, 2, 3],
    );
    let decoded = decode_png(&keyed[..], DECODE).unwrap();
    assert_eq!(decoded.rgb.data(), &[255, 255, 255, 1, 2, 3]);
    assert_eq!(decoded.gray.data(), &[255, 2]);
    assert_eq!(
        decode_png_gray(&keyed[..], DECODE).unwrap().data(),
        decoded.gray.data()
    );

    // 16-bit gray with a 16-bit key. 0x1234 matches in full and turns white;
    // 0x12ff shares the high byte but must keep its gray value 0x12.
    let samples = [0x12, 0x34, 0x12, 0xff];
    let keyed = encode_variant(
        2,
        1,
        png::ColorType::Grayscale,
        png::BitDepth::Sixteen,
        None,
        Some(&[0x12, 0x34]),
        &samples,
    );
    let decoded = decode_png(&keyed[..], DECODE).unwrap();
    assert_eq!(decoded.gray.data(), &[255, 0x12]);
    assert_eq!(decoded.rgb.data(), &[255, 255, 255, 0x12, 0x12, 0x12]);
    assert_eq!(
        decode_png_gray(&keyed[..], DECODE).unwrap().data(),
        decoded.gray.data()
    );
}

#[test]
fn encoder_is_deterministic_and_round_trips() {
    let gray = [0, 30, 255, 80, 120, 200];
    let gray_pixels = PixelBuffer::Gray {
        width: 3,
        height: 2,
        stride: 3,
        data: &gray,
    };
    assert_eq!(encode_png(gray_pixels).unwrap(), fixture("gray8.png"));
    let encoded = encode_png(PixelBuffer::Rgb {
        width: 3,
        height: 2,
        stride: 9,
        data: RGB,
    })
    .unwrap();
    assert_eq!(encoded, fixture("rgb8.png"));
    assert_eq!(
        decode_png(encoded.as_slice(), DECODE).unwrap().rgb.data(),
        RGB
    );
}

#[test]
fn fast_encoder_is_lossless_for_managed_intermediates() {
    for pixels in [
        PixelBuffer::Gray {
            width: 6,
            height: 1,
            stride: 6,
            data: &[0, 30, 255, 80, 120, 200],
        },
        PixelBuffer::Rgb {
            width: 3,
            height: 2,
            stride: 9,
            data: RGB,
        },
    ] {
        let expected = match pixels {
            PixelBuffer::Gray { data, .. } => data
                .iter()
                .flat_map(|value| [*value; 3])
                .collect::<Vec<_>>(),
            PixelBuffer::Rgb { data, .. } => data.to_vec(),
        };
        let encoded = encode_png_fast(pixels).unwrap();
        assert_eq!(
            decode_png(encoded.as_slice(), DECODE).unwrap().rgb.data(),
            expected
        );
    }
}

#[test]
fn admission_precedes_allocation_and_inflate() {
    let oversized = fixture("oversized-dimensions.png");
    let error = decode_png(oversized.as_slice(), DECODE).unwrap_err();
    assert!(matches!(
        error,
        RasterError::TooLarge(message) if message.contains("100000x100000")
    ));
    assert_eq!(
        read_png_dimensions(fixture("rgba8.png").as_slice(), DECODE).unwrap(),
        (2, 2)
    );
    assert!(read_png_dimensions(fixture("corrupt-crc.png").as_slice(), DECODE).is_err());

    let compressed_error = decode_png(
        fixture("rgb8.png").as_slice(),
        DecodeLimits {
            max_compressed_bytes: 1,
            ..DECODE
        },
    )
    .unwrap_err();
    assert!(compressed_error
        .to_string()
        .contains("compressed image data exceeds"));
    assert!(
        read_png_passthrough(fixture("high-compression.png").as_slice(), PASSTHROUGH)
            .unwrap_err()
            .to_string()
            .contains("longer than expected")
    );
}

#[test]
fn ordinary_decode_enforces_pixel_limits_without_a_compression_ratio_ceiling() {
    let width = 1_000;
    let height = 1_000;
    let row = vec![0; (width + 1) * height];
    let compressed_png = make_png(width, height, PngColorType::Gray8, &row, None, false);
    let limits = DecodeLimits {
        max_pixels: 1_000_000,
        max_dimension: 1_000,
        max_compressed_bytes: 1024 * 1024,
    };

    let decoded = decode_png(compressed_png.as_slice(), limits).unwrap();
    assert_eq!(
        (decoded.gray.width(), decoded.gray.height()),
        (width, height)
    );

    let too_few_pixels = DecodeLimits {
        max_pixels: 999_999,
        ..limits
    };
    assert!(matches!(
        decode_png(compressed_png.as_slice(), too_few_pixels),
        Err(RasterError::TooLarge(message))
            if message.contains("1000x1000 exceeds the 999999 px limit")
    ));
}

#[test]
fn admits_uncompressed_rows_and_refuses_data_far_beyond_the_pixels() {
    let (width, height) = (48usize, 900usize);
    let rows: Vec<u8> = (0..height)
        .flat_map(|y| std::iter::once(0).chain((0..width).map(move |x| (x * 7 + y * 13) as u8)))
        .collect();
    // Simple writers store each row as a deflate block of its own.
    let mut stored = vec![0x78, 0x01];
    for (y, row) in rows.chunks(width + 1).enumerate() {
        let len = row.len() as u16;
        stored.push(u8::from(y + 1 == height));
        stored.extend(len.to_le_bytes());
        stored.extend((!len).to_le_bytes());
        stored.extend(row);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &rows {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    stored.extend((b << 16 | a).to_be_bytes());
    assert!(stored.len() > rows.len() * 11 / 10);
    let png = |idat: &[u8]| {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend((width as u32).to_be_bytes());
        ihdr.extend((height as u32).to_be_bytes());
        ihdr.extend([8, 0, 0, 0, 0]);
        append_chunk(&mut png, b"IHDR", &ihdr);
        append_chunk(&mut png, b"IDAT", idat);
        append_chunk(&mut png, b"IEND", &[]);
        png
    };
    let kept = read_png_passthrough(png(&stored).as_slice(), PASSTHROUGH).unwrap();
    assert_eq!(kept.idat, stored);
    read_png_metadata(png(&stored).as_slice(), PASSTHROUGH).unwrap();

    let mut padded = stored;
    padded.resize(rows.len() * 2 + height * 10 + 64 * 1024 + 1, 0);
    for error in [
        read_png_passthrough(png(&padded).as_slice(), PASSTHROUGH).unwrap_err(),
        read_png_metadata(png(&padded).as_slice(), PASSTHROUGH).unwrap_err(),
    ] {
        assert!(error.to_string().contains("compressed image data exceeds"));
    }
}

#[test]
fn admits_tall_narrow_images_flushed_at_every_row() {
    let height = 40_000usize;
    let tall = PassthroughLimits {
        max_dimension: height as u32,
        ..PASSTHROUGH
    };
    for width in [1usize, 2, 8] {
        let png = |idat: &[u8]| {
            let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
            let mut ihdr = Vec::new();
            ihdr.extend((width as u32).to_be_bytes());
            ihdr.extend((height as u32).to_be_bytes());
            ihdr.extend([8, 0, 0, 0, 0]);
            append_chunk(&mut png, b"IHDR", &ihdr);
            append_chunk(&mut png, b"IDAT", idat);
            append_chunk(&mut png, b"IEND", &[]);
            png
        };
        let pixel = |x: usize, y: usize| (x * 7 + y * 13 + y / 251) as u8;
        let mut largest = 0;
        for level in [Compression::none(), Compression::default()] {
            let mut encoder = ZlibEncoder::new(Vec::new(), level);
            for y in 0..height {
                let row: Vec<u8> = std::iter::once(0)
                    .chain((0..width).map(|x| pixel(x, y)))
                    .collect();
                encoder.write_all(&row).unwrap();
                encoder.flush().unwrap();
            }
            let idat = encoder.finish().unwrap();
            largest = largest.max(idat.len());
            let file = png(&idat);
            let kept = read_png_passthrough(file.as_slice(), tall).unwrap();
            assert_eq!(kept.idat, idat, "{width} px");
            read_png_metadata(file.as_slice(), tall).unwrap();
            let decoded = decode_png_gray(
                file.as_slice(),
                DecodeLimits {
                    max_pixels: tall.max_pixels,
                    max_dimension: tall.max_dimension,
                    max_compressed_bytes: file.len(),
                },
            )
            .unwrap();
            assert_eq!(decoded.data()[width * 1_000], pixel(0, 1_000), "{width} px");
        }
        // A block and a flush of its own cost every row ten bytes beside its pixels.
        assert!(
            largest >= height * (width + 1 + 10),
            "{width} px: {largest}"
        );

        let padded = vec![0; height * (2 * (width + 1) + 10) + 64 * 1024 + 1];
        for error in [
            read_png_passthrough(png(&padded).as_slice(), tall).unwrap_err(),
            read_png_metadata(png(&padded).as_slice(), tall).unwrap_err(),
        ] {
            assert!(
                error.to_string().contains("compressed image data exceeds"),
                "{width} px: {error}"
            );
        }
    }
}

#[test]
fn rejects_truncation_and_short_or_long_inflated_payloads() {
    for name in [
        "truncated-chunk.png",
        "missing-iend.png",
        "short-idat.png",
        "long-idat.png",
    ] {
        let bytes = fixture(name);
        assert!(
            read_png_passthrough(bytes.as_slice(), PASSTHROUGH).is_err(),
            "{name}"
        );
        assert!(decode_png(bytes.as_slice(), DECODE).is_err(), "{name}");
    }
}

#[test]
fn passthrough_rejects_invalid_scanline_filters_across_stream_boundaries() {
    for (color_type, row_bytes_list) in [
        (PngColorType::Gray8, [8191usize, 8192, 8193]),
        (PngColorType::Rgb8, [8190usize, 8193, 8196]),
    ] {
        for row_bytes in row_bytes_list {
            let mut rows = vec![0; (row_bytes + 1) * 2];
            rows[row_bytes + 1] = 5;
            let png = make_png(
                row_bytes / color_type.channels_for_test(),
                2,
                color_type,
                &rows,
                None,
                true,
            );
            assert!(read_png_passthrough(&png[..], PASSTHROUGH).is_err());
            assert!(decode_png(&png[..], DECODE).is_err());
        }
    }
}

#[test]
fn phys_preserves_horizontal_and_vertical_density() {
    let png = make_png(
        3,
        2,
        PngColorType::Rgb8,
        &[0; 20],
        Some((11811, 23622)),
        true,
    );
    assert_eq!(
        read_png_metadata(&png[..], PASSTHROUGH).unwrap().density,
        Some(PngDensity {
            x_dpi: 300,
            y_dpi: 600
        })
    );
}

#[test]
fn passthrough_rejects_invalid_filter_in_first_middle_and_last_rows() {
    for color_type in [PngColorType::Gray8, PngColorType::Rgb8] {
        let channels = color_type.channels_for_test();
        let width = 3;
        let row_length = width * channels + 1;
        for bad_row in 0..3 {
            let mut rows = vec![0; row_length * 3];
            rows[bad_row * row_length] = 5;
            let png = make_png(width, 3, color_type, &rows, None, true);
            assert!(read_png_passthrough(&png[..], PASSTHROUGH).is_err());
        }
    }
}

#[test]
fn rejects_crc_valid_malformed_chunks_and_single_invalid_ihdr_fields() {
    let valid_ihdr = [0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0];
    let valid_idat = zlib_compress(&[0, 10, 20, 30]);

    // Duplicate CRC-valid 13-byte IHDR.
    let mut dup_ihdr = b"\x89PNG\r\n\x1a\n".to_vec();
    append_chunk(&mut dup_ihdr, b"IHDR", &valid_ihdr);
    append_chunk(&mut dup_ihdr, b"IHDR", &valid_ihdr);
    append_chunk(&mut dup_ihdr, b"IDAT", &valid_idat);
    append_chunk(&mut dup_ihdr, b"IEND", &[]);
    assert!(read_png_passthrough(&dup_ihdr[..], PASSTHROUGH)
        .unwrap_err()
        .to_string()
        .contains("Invalid PNG IHDR"));

    // Wrong-length CRC-valid IHDR (12 bytes).
    let mut short_ihdr = b"\x89PNG\r\n\x1a\n".to_vec();
    append_chunk(&mut short_ihdr, b"IHDR", &valid_ihdr[..12]);
    append_chunk(&mut short_ihdr, b"IEND", &[]);
    assert!(read_png_dimensions(&short_ihdr[..], DECODE)
        .unwrap_err()
        .to_string()
        .contains("Invalid PNG IHDR"));

    // Nonempty CRC-valid IEND after valid IDAT.
    let mut nonempty_iend = b"\x89PNG\r\n\x1a\n".to_vec();
    append_chunk(&mut nonempty_iend, b"IHDR", &valid_ihdr);
    append_chunk(&mut nonempty_iend, b"IDAT", &valid_idat);
    append_chunk(&mut nonempty_iend, b"IEND", &[0]);
    assert!(read_png_passthrough(&nonempty_iend[..], PASSTHROUGH)
        .unwrap_err()
        .to_string()
        .contains("Invalid PNG IEND length"));

    // CRC-valid grayscale tRNS after nonempty IDAT.
    let gray_ihdr = [0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0];
    let gray_idat = zlib_compress(&[0, 42]);
    let mut post_idat_trns = b"\x89PNG\r\n\x1a\n".to_vec();
    append_chunk(&mut post_idat_trns, b"IHDR", &gray_ihdr);
    append_chunk(&mut post_idat_trns, b"IDAT", &gray_idat);
    append_chunk(&mut post_idat_trns, b"tRNS", &[0, 0]);
    append_chunk(&mut post_idat_trns, b"IEND", &[]);
    assert!(read_png_metadata(&post_idat_trns[..], PASSTHROUGH)
        .unwrap_err()
        .to_string()
        .contains("after IDAT"));
    assert!(read_png_passthrough(&post_idat_trns[..], PASSTHROUGH)
        .unwrap_err()
        .to_string()
        .contains("after IDAT"));

    // Ordinary RGB8 PNG with a CRC-valid malformed optional PLTE: metadata/passthrough skip it,
    // while decode validates and rejects it.
    let mut optional_bad_plte = b"\x89PNG\r\n\x1a\n".to_vec();
    append_chunk(&mut optional_bad_plte, b"IHDR", &valid_ihdr);
    append_chunk(&mut optional_bad_plte, b"PLTE", &[0]);
    append_chunk(&mut optional_bad_plte, b"IDAT", &valid_idat);
    append_chunk(&mut optional_bad_plte, b"IEND", &[]);
    assert_eq!(
        read_png_metadata(&optional_bad_plte[..], PASSTHROUGH)
            .unwrap()
            .width,
        1
    );
    assert_eq!(
        read_png_passthrough(&optional_bad_plte[..], PASSTHROUGH)
            .unwrap()
            .width,
        1
    );
    assert!(decode_png(&optional_bad_plte[..], DECODE)
        .unwrap_err()
        .to_string()
        .contains("Invalid PNG palette"));

    // CRC-valid IHDR-only admission checks via read_png_dimensions (one fault per case).
    let ihdr_only = |ihdr: [u8; 13]| {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        append_chunk(&mut png, b"IHDR", &ihdr);
        png
    };
    for (w, h) in [(0u32, 1u32), (1, 0)] {
        let mut ihdr = valid_ihdr;
        ihdr[..4].copy_from_slice(&w.to_be_bytes());
        ihdr[4..8].copy_from_slice(&h.to_be_bytes());
        assert!(matches!(
            read_png_dimensions(&ihdr_only(ihdr)[..], DECODE),
            Err(RasterError::Invalid(msg)) if msg.contains("non-zero")
        ));
    }
    for (w, h) in [(1_001u32, 1u32), (1, 1_001)] {
        let mut ihdr = valid_ihdr;
        ihdr[..4].copy_from_slice(&w.to_be_bytes());
        ihdr[4..8].copy_from_slice(&h.to_be_bytes());
        assert!(matches!(
            read_png_dimensions(&ihdr_only(ihdr)[..], DECODE),
            Err(RasterError::TooLarge(msg)) if msg.contains("cleanup guardrails")
        ));
    }
    for (index, bad_value) in [(8usize, 4u8), (10, 1), (11, 1), (12, 2)] {
        let mut ihdr = valid_ihdr;
        ihdr[index] = bad_value;
        assert!(matches!(
            read_png_dimensions(&ihdr_only(ihdr)[..], DECODE),
            Err(RasterError::Invalid(msg))
                if msg.contains("Invalid PNG bit depth, compression, filter, or interlace method")
        ));
    }
}

#[test]
fn enforces_exact_split_idat_iccp_and_inflated_stream_boundaries() {
    // Split IDAT exact combined compressed-byte ceiling vs one byte under.
    let split = make_png(
        3,
        2,
        PngColorType::Rgb8,
        &[
            0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 0, 15, 25, 35, 45, 55, 65, 75, 85, 95,
        ],
        None,
        true,
    );
    let combined_idat_len = source_idat(&split).len();
    let decoded = decode_png(
        &split[..],
        DecodeLimits {
            max_compressed_bytes: combined_idat_len,
            ..DECODE
        },
    )
    .unwrap();
    assert_eq!(decoded.rgb.data(), RGB);
    assert!(decode_png(
        &split[..],
        DecodeLimits {
            max_compressed_bytes: combined_idat_len - 1,
            ..DECODE
        },
    )
    .unwrap_err()
    .to_string()
    .contains("compressed image data exceeds"));

    // Two 8,192-byte filtered grayscale rows (8,191 px wide) without tripping the dimension cap.
    let wide_passthrough = PassthroughLimits {
        max_pixels: 1_000_000,
        max_dimension: 16_384,
        max_icc_profile_bytes: 1024 * 1024,
    };
    let wide_decode = DecodeLimits {
        max_pixels: 1_000_000,
        max_dimension: 16_384,
        max_compressed_bytes: 1024 * 1024,
    };
    let valid_wide_rows = vec![0u8; 8_192 * 2];
    let valid_wide = make_png(8_191, 2, PngColorType::Gray8, &valid_wide_rows, None, true);
    let passthrough = read_png_passthrough(&valid_wide[..], wide_passthrough).unwrap();
    assert_eq!((passthrough.width, passthrough.height), (8_191, 2));
    assert_eq!(passthrough.idat, source_idat(&valid_wide));

    let mut bad_filter_rows = valid_wide_rows;
    bad_filter_rows[8_192] = 5;
    let bad_filter_wide = make_png(8_191, 2, PngColorType::Gray8, &bad_filter_rows, None, true);
    assert!(read_png_passthrough(&bad_filter_wide[..], wide_passthrough)
        .unwrap_err()
        .to_string()
        .contains("Unsupported PNG filter: 5"));
    assert!(decode_png(&bad_filter_wide[..], wide_decode)
        .unwrap_err()
        .to_string()
        .contains("Unsupported PNG filter: 5"));

    // 2x2 Gray8 with 5 inflated bytes (complete row 0 + partial row 1) reports exact byte count.
    let mut short_2x2 = b"\x89PNG\r\n\x1a\n".to_vec();
    append_chunk(
        &mut short_2x2,
        b"IHDR",
        &[0, 0, 0, 2, 0, 0, 0, 2, 8, 0, 0, 0, 0],
    );
    append_chunk(&mut short_2x2, b"IDAT", &zlib_compress(&[0, 10, 20, 0, 30]));
    append_chunk(&mut short_2x2, b"IEND", &[]);
    assert!(decode_png(&short_2x2[..], DECODE)
        .unwrap_err()
        .to_string()
        .contains("expected 6 bytes, got 5"));
    assert!(decode_png_gray(&short_2x2[..], DECODE)
        .unwrap_err()
        .to_string()
        .contains("expected 6 bytes, got 5"));

    // iCCP helper: valid 1x1 Gray8 PNG with a custom iCCP chunk.
    let with_iccp = |iccp_payload: &[u8]| {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        append_chunk(&mut png, b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0]);
        append_chunk(&mut png, b"iCCP", iccp_payload);
        append_chunk(&mut png, b"IDAT", &zlib_compress(&[0, 10]));
        append_chunk(&mut png, b"IEND", &[]);
        png
    };

    // Compressed iCCP limit: chunk length > inflated length (8 bytes).
    let short_profile = b"12345678";
    let mut short_iccp = b"icc\0\0".to_vec();
    short_iccp.extend_from_slice(&zlib_compress(short_profile));
    assert!(short_iccp.len() > short_profile.len());
    let short_iccp_png = with_iccp(&short_iccp);
    assert_eq!(
        read_png_metadata(
            &short_iccp_png[..],
            PassthroughLimits {
                max_icc_profile_bytes: short_iccp.len(),
                ..PASSTHROUGH
            },
        )
        .unwrap()
        .icc_profile
        .as_deref(),
        Some(short_profile.as_slice())
    );
    assert!(read_png_metadata(
        &short_iccp_png[..],
        PassthroughLimits {
            max_icc_profile_bytes: short_iccp.len() - 1,
            ..PASSTHROUGH
        },
    )
    .unwrap_err()
    .to_string()
    .contains("compressed ICC profile exceeds"));

    // Inflated iCCP limit: 256-byte compressible profile fits in small chunk.
    let compressible_profile = vec![b'A'; 256];
    let mut inflated_iccp = b"icc\0\0".to_vec();
    inflated_iccp.extend_from_slice(&zlib_compress(&compressible_profile));
    assert!(inflated_iccp.len() < 255);
    let inflated_iccp_png = with_iccp(&inflated_iccp);
    assert_eq!(
        read_png_metadata(
            &inflated_iccp_png[..],
            PassthroughLimits {
                max_icc_profile_bytes: 256,
                ..PASSTHROUGH
            },
        )
        .unwrap()
        .icc_profile
        .as_deref(),
        Some(compressible_profile.as_slice())
    );
    assert!(read_png_metadata(
        &inflated_iccp_png[..],
        PassthroughLimits {
            max_icc_profile_bytes: 255,
            ..PASSTHROUGH
        },
    )
    .unwrap_err()
    .to_string()
    .contains("PNG ICC profile exceeds the 255-byte safety limit"));

    // iCCP header fields: 79-byte name passes; empty, 80-byte name, and method 1 fail.
    let compressed_short = zlib_compress(short_profile);
    let mut name_79 = vec![b'p'; 79];
    name_79.extend_from_slice(&[0, 0]);
    name_79.extend_from_slice(&compressed_short);
    assert_eq!(
        read_png_metadata(&with_iccp(&name_79)[..], PASSTHROUGH)
            .unwrap()
            .icc_profile
            .as_deref(),
        Some(short_profile.as_slice())
    );

    let mut empty_name = vec![0, 0];
    empty_name.extend_from_slice(&compressed_short);
    let mut name_80 = vec![b'p'; 80];
    name_80.extend_from_slice(&[0, 0]);
    name_80.extend_from_slice(&compressed_short);
    let mut bad_method = b"icc\0\x01".to_vec();
    bad_method.extend_from_slice(&compressed_short);
    for invalid_iccp in [empty_name, name_80, bad_method] {
        assert!(
            read_png_metadata(&with_iccp(&invalid_iccp)[..], PASSTHROUGH)
                .unwrap_err()
                .to_string()
                .contains("Invalid PNG iCCP profile header")
        );
    }
}

#[test]
fn rejects_adam7_indexed_and_16bit_passthrough_and_reports_chroma_probe() {
    // 1x1 RGB8 Adam7: decodes cleanly and reads metadata, but passthrough requires normalization.
    let adam7_1x1 = make_adam7_png(1, 1, &[10, 20, 30], None);
    assert_eq!(
        decode_png(&adam7_1x1[..], DECODE).unwrap().rgb.data(),
        &[10, 20, 30]
    );
    let meta = read_png_metadata(&adam7_1x1[..], PASSTHROUGH).unwrap();
    assert_eq!(
        (meta.width, meta.height, meta.color_type),
        (1, 1, PngColorType::Rgb8)
    );
    assert!(read_png_passthrough(&adam7_1x1[..], PASSTHROUGH)
        .unwrap_err()
        .to_string()
        .contains("PNG representation requires pixel normalization"));

    // Indexed-8 noninterlaced and 16-bit noninterlaced also require normalization.
    let indexed8 = encode_variant(
        1,
        1,
        png::ColorType::Indexed,
        png::BitDepth::Eight,
        Some(&[10, 20, 30]),
        None,
        &[0],
    );
    assert!(read_png_passthrough(&indexed8[..], PASSTHROUGH)
        .unwrap_err()
        .to_string()
        .contains("PNG representation requires pixel normalization"));

    let gray16 = encode_variant(
        1,
        1,
        png::ColorType::Grayscale,
        png::BitDepth::Sixteen,
        None,
        None,
        &[0x12, 0x34],
    );
    assert!(read_png_passthrough(&gray16[..], PASSTHROUGH)
        .unwrap_err()
        .to_string()
        .contains("PNG representation requires pixel normalization"));

    // Chroma probe reports grayscale/gray-alpha as achromatic and RGB/RGBA/indexed as chromatic.
    assert!(!png_may_have_chroma(fixture("gray8.png").as_slice(), DECODE).unwrap());
    assert!(!png_may_have_chroma(fixture("gray-alpha8.png").as_slice(), DECODE).unwrap());
    assert!(png_may_have_chroma(fixture("rgb8.png").as_slice(), DECODE).unwrap());
    assert!(png_may_have_chroma(fixture("rgba8.png").as_slice(), DECODE).unwrap());
    assert!(png_may_have_chroma(&indexed8[..], DECODE).unwrap());
}

#[test]
fn decodes_independent_paeth_oracle_keyed_gray8_and_two_row_gray16() {
    // Independent Paeth oracle: filtered [0, 35, 40, 4, 251, 0] -> literal [35, 40, 30, 35].
    let paeth_png = make_png(
        2,
        2,
        PngColorType::Gray8,
        &[0, 35, 40, 4, 251, 0],
        None,
        false,
    );
    assert_eq!(
        decode_png(&paeth_png[..], DECODE).unwrap().gray.data(),
        &[35, 40, 30, 35]
    );
    assert_eq!(
        decode_png_gray(&paeth_png[..], DECODE).unwrap().data(),
        &[35, 40, 30, 35]
    );

    // Ordinary Gray8 [0, 42] with key 0 -> [255, 42] in gray and [255,255,255, 42,42,42] in RGB.
    let keyed_gray8 = encode_variant(
        2,
        1,
        png::ColorType::Grayscale,
        png::BitDepth::Eight,
        None,
        Some(&[0, 0]),
        &[0, 42],
    );
    let full = decode_png(&keyed_gray8[..], DECODE).unwrap();
    assert_eq!(full.gray.data(), &[255, 42]);
    assert_eq!(full.rgb.data(), &[255, 255, 255, 42, 42, 42]);
    assert_eq!(
        decode_png_gray(&keyed_gray8[..], DECODE).unwrap().data(),
        &[255, 42]
    );
    assert_eq!(
        decode_png_composited_rgb(&keyed_gray8[..], DECODE)
            .unwrap()
            .data(),
        &[255, 255, 255, 42, 42, 42]
    );

    // Noninterlaced 1x2 Gray16: expanded gray-only decoder must advance row index across rows.
    let gray16_2row = encode_variant(
        1,
        2,
        png::ColorType::Grayscale,
        png::BitDepth::Sixteen,
        None,
        None,
        &[0x12, 0x34, 0x56, 0x78],
    );
    assert_eq!(
        decode_png_gray(&gray16_2row[..], DECODE).unwrap().data(),
        &[0x12, 0x56]
    );
}

#[test]
fn enforces_palette_trns_and_writer_stride_boundaries() {
    // Valid 256-entry (768-byte) PLTE + 256-byte indexed tRNS referencing entry 0 and entry 255.
    let mut palette_768 = vec![0u8; 768];
    palette_768[0..3].copy_from_slice(&[10, 20, 30]);
    palette_768[765..768].copy_from_slice(&[40, 50, 60]);
    let mut trns_256 = vec![255u8; 256];
    trns_256[255] = 0;

    let mut indexed_max = b"\x89PNG\r\n\x1a\n".to_vec();
    append_chunk(
        &mut indexed_max,
        b"IHDR",
        &[0, 0, 0, 2, 0, 0, 0, 1, 8, 3, 0, 0, 0],
    );
    append_chunk(&mut indexed_max, b"PLTE", &palette_768);
    append_chunk(&mut indexed_max, b"tRNS", &trns_256);
    append_chunk(&mut indexed_max, b"IDAT", &zlib_compress(&[0, 0, 255]));
    append_chunk(&mut indexed_max, b"IEND", &[]);

    assert_eq!(
        read_png_metadata(&indexed_max[..], PASSTHROUGH)
            .unwrap()
            .color_type,
        PngColorType::Indexed
    );
    assert_eq!(
        decode_png(&indexed_max[..], DECODE).unwrap().rgb.data(),
        &[10, 20, 30, 40, 50, 60]
    );
    assert_eq!(
        decode_png_composited_rgb(&indexed_max[..], DECODE)
            .unwrap()
            .data(),
        &[10, 20, 30, 255, 255, 255]
    );

    // Invalid PLTEs on ordinary RGB8 (771 bytes triplet-aligned, 0 bytes, duplicate 3-byte).
    let rgb_ihdr = [0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0];
    let rgb_idat = zlib_compress(&[0, 1, 2, 3]);
    for pltes in [
        vec![vec![0u8; 771]],
        vec![vec![]],
        vec![vec![1, 2, 3], vec![4, 5, 6]],
    ] {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        append_chunk(&mut png, b"IHDR", &rgb_ihdr);
        for plte in pltes {
            append_chunk(&mut png, b"PLTE", &plte);
        }
        append_chunk(&mut png, b"IDAT", &rgb_idat);
        append_chunk(&mut png, b"IEND", &[]);
        assert!(decode_png(&png[..], DECODE)
            .unwrap_err()
            .to_string()
            .contains("Invalid PNG palette"));
    }

    // Invalid indexed tRNS lengths (0 and 257 bytes) fail in both decode and metadata modes.
    for bad_trns_len in [0usize, 257] {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        append_chunk(&mut png, b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 3, 0, 0, 0]);
        append_chunk(&mut png, b"PLTE", &palette_768);
        append_chunk(&mut png, b"tRNS", &vec![255u8; bad_trns_len]);
        append_chunk(&mut png, b"IDAT", &zlib_compress(&[0, 0]));
        append_chunk(&mut png, b"IEND", &[]);
        assert!(decode_png(&png[..], DECODE)
            .unwrap_err()
            .to_string()
            .contains("Invalid PNG transparency table"));
        assert!(read_png_metadata(&png[..], PASSTHROUGH)
            .unwrap_err()
            .to_string()
            .contains("Invalid PNG transparency table"));
    }

    // Duplicate valid tRNS chunks before IDAT: grayscale and indexed.
    let mut dup_gray_trns = b"\x89PNG\r\n\x1a\n".to_vec();
    append_chunk(
        &mut dup_gray_trns,
        b"IHDR",
        &[0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0],
    );
    append_chunk(&mut dup_gray_trns, b"tRNS", &[0, 1]);
    append_chunk(&mut dup_gray_trns, b"tRNS", &[0, 2]);
    append_chunk(&mut dup_gray_trns, b"IDAT", &zlib_compress(&[0, 1]));
    append_chunk(&mut dup_gray_trns, b"IEND", &[]);
    assert!(decode_png(&dup_gray_trns[..], DECODE)
        .unwrap_err()
        .to_string()
        .contains("Invalid PNG transparency table"));
    assert!(read_png_metadata(&dup_gray_trns[..], PASSTHROUGH)
        .unwrap_err()
        .to_string()
        .contains("Duplicate PNG tRNS chunk"));

    let mut dup_idx_trns = b"\x89PNG\r\n\x1a\n".to_vec();
    append_chunk(
        &mut dup_idx_trns,
        b"IHDR",
        &[0, 0, 0, 1, 0, 0, 0, 1, 8, 3, 0, 0, 0],
    );
    append_chunk(&mut dup_idx_trns, b"PLTE", &[10, 20, 30]);
    append_chunk(&mut dup_idx_trns, b"tRNS", &[255]);
    append_chunk(&mut dup_idx_trns, b"tRNS", &[128]);
    append_chunk(&mut dup_idx_trns, b"IDAT", &zlib_compress(&[0, 0]));
    append_chunk(&mut dup_idx_trns, b"IEND", &[]);
    assert!(read_png_metadata(&dup_idx_trns[..], PASSTHROUGH)
        .unwrap_err()
        .to_string()
        .contains("Duplicate PNG tRNS chunk"));

    // Gray8 tRNS key 255 accepted; key 256 rejected before decode.
    let mut gray_key_255 = b"\x89PNG\r\n\x1a\n".to_vec();
    append_chunk(
        &mut gray_key_255,
        b"IHDR",
        &[0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0],
    );
    append_chunk(&mut gray_key_255, b"tRNS", &[0x00, 0xFF]);
    append_chunk(&mut gray_key_255, b"IDAT", &zlib_compress(&[0, 10]));
    append_chunk(&mut gray_key_255, b"IEND", &[]);
    assert_eq!(
        read_png_metadata(&gray_key_255[..], PASSTHROUGH)
            .unwrap()
            .transparency,
        Some(PngTransparencyKey::Gray(255))
    );
    assert_eq!(
        decode_png(&gray_key_255[..], DECODE).unwrap().gray.data(),
        &[10]
    );

    let mut gray_key_256 = b"\x89PNG\r\n\x1a\n".to_vec();
    append_chunk(
        &mut gray_key_256,
        b"IHDR",
        &[0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0],
    );
    append_chunk(&mut gray_key_256, b"tRNS", &[0x01, 0x00]);
    append_chunk(&mut gray_key_256, b"IDAT", &zlib_compress(&[0, 10]));
    append_chunk(&mut gray_key_256, b"IEND", &[]);
    assert!(read_png_metadata(&gray_key_256[..], PASSTHROUGH)
        .unwrap_err()
        .to_string()
        .contains("exceeds its bit depth"));
    assert!(decode_png(&gray_key_256[..], DECODE)
        .unwrap_err()
        .to_string()
        .contains("exceeds its bit depth"));

    // Writer guards: singly zero axes, padded stride, short stride, and buffer length boundaries.
    for (width, height) in [(0usize, 1usize), (1, 0)] {
        assert!(matches!(
            encode_png(PixelBuffer::Gray {
                width,
                height,
                stride: width,
                data: &[],
            }),
            Err(RasterError::Invalid(msg)) if msg.contains("non-zero")
        ));
    }
    for padded_buf in [&[1u8, 2, 99, 3, 4][..], &[1u8, 2, 99, 3, 4, 88][..]] {
        let encoded = encode_png(PixelBuffer::Gray {
            width: 2,
            height: 2,
            stride: 3,
            data: padded_buf,
        })
        .unwrap();
        assert_eq!(
            decode_png(&encoded[..], DECODE).unwrap().gray.data(),
            &[1, 2, 3, 4]
        );
    }
    assert!(encode_png(PixelBuffer::Gray {
        width: 2,
        height: 2,
        stride: 1,
        data: &[1, 2, 3, 4],
    })
    .unwrap_err()
    .to_string()
    .contains("stride is shorter"));
    assert!(encode_png(PixelBuffer::Gray {
        width: 2,
        height: 2,
        stride: 3,
        data: &[1, 2, 99, 3],
    })
    .unwrap_err()
    .to_string()
    .contains("buffer is too short"));
}

#[test]
fn ignores_short_unitless_and_sub_one_dpi_phys_chunks() {
    let idat_bytes = zlib_compress(&[
        0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 0, 15, 25, 35, 45, 55, 65, 75, 85, 95,
    ]);
    let midpoint = idat_bytes.len() / 2;
    let build_with_phys = |phys: &[u8]| {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        append_chunk(&mut png, b"IHDR", &[0, 0, 0, 3, 0, 0, 0, 2, 8, 2, 0, 0, 0]);
        append_chunk(&mut png, b"pHYs", phys);
        append_chunk(&mut png, b"IDAT", &idat_bytes[..midpoint]);
        append_chunk(&mut png, b"IDAT", &idat_bytes[midpoint..]);
        append_chunk(&mut png, b"IEND", &[]);
        png
    };

    // Short CRC-valid pHYs (4 bytes), unit-0 positive axes, and sub-1-DPI on either axis -> None.
    let unit_0_pos: Vec<u8> = [
        11_811u32.to_be_bytes().as_slice(),
        &11_811u32.to_be_bytes(),
        &[0],
    ]
    .concat();
    let sub_x: Vec<u8> = [
        1u32.to_be_bytes().as_slice(),
        &11_811u32.to_be_bytes(),
        &[1],
    ]
    .concat();
    let sub_y: Vec<u8> = [
        11_811u32.to_be_bytes().as_slice(),
        &1u32.to_be_bytes(),
        &[1],
    ]
    .concat();

    for phys in [&[0u8, 0, 0, 1][..], &unit_0_pos, &sub_x, &sub_y] {
        let png = build_with_phys(phys);
        assert_eq!(
            read_png_metadata(&png[..], PASSTHROUGH).unwrap().density,
            None
        );
        let passthrough = read_png_passthrough(&png[..], PASSTHROUGH).unwrap();
        assert_eq!(passthrough.density, None);
        assert_eq!(passthrough.density_ppm, None);
        assert_eq!(passthrough.idat, idat_bytes);
    }

    // Asymmetric 300x600 DPI control keeps density and exact concatenated IDAT.
    let asym: Vec<u8> = [
        11_811u32.to_be_bytes().as_slice(),
        &23_622u32.to_be_bytes(),
        &[1],
    ]
    .concat();
    let png = build_with_phys(&asym);
    let passthrough = read_png_passthrough(&png[..], PASSTHROUGH).unwrap();
    assert_eq!(
        passthrough.density,
        Some(PngDensity {
            x_dpi: 300,
            y_dpi: 600
        })
    );
    assert_eq!(passthrough.idat, idat_bytes);
}

fn zlib_compress(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{FIXTURES}/{name}")).unwrap()
}

fn encode_variant(
    width: u32,
    height: u32,
    color: png::ColorType,
    depth: png::BitDepth,
    palette: Option<&[u8]>,
    trns: Option<&[u8]>,
    data: &[u8],
) -> Vec<u8> {
    let mut output = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut output, width, height);
        encoder.set_color(color);
        encoder.set_depth(depth);
        if let Some(palette) = palette {
            encoder.set_palette(palette);
        }
        if let Some(trns) = trns {
            encoder.set_trns(trns);
        }
        encoder
            .write_header()
            .unwrap()
            .write_image_data(data)
            .unwrap();
    }
    output
}

fn make_adam7_png(width: usize, height: usize, pixels: &[u8], trns: Option<&[u8]>) -> Vec<u8> {
    const PASSES: [(usize, usize, usize, usize); 7] = [
        (0, 0, 8, 8),
        (4, 0, 8, 8),
        (0, 4, 4, 8),
        (2, 0, 4, 4),
        (0, 2, 2, 4),
        (1, 0, 2, 2),
        (0, 1, 1, 2),
    ];
    let mut rows = Vec::new();
    for (x_start, y_start, x_step, y_step) in PASSES {
        let pass_width = width.saturating_sub(x_start).div_ceil(x_step);
        // An empty pass has no scanlines, so it must not emit filter bytes.
        let pass_height = if pass_width == 0 {
            0
        } else {
            height.saturating_sub(y_start).div_ceil(y_step)
        };
        for pass_y in 0..pass_height {
            rows.push(0);
            for pass_x in 0..pass_width {
                let x = x_start + pass_x * x_step;
                let y = y_start + pass_y * y_step;
                rows.extend_from_slice(&pixels[(y * width + x) * 3..(y * width + x + 1) * 3]);
            }
        }
    }
    let mut compressed = ZlibEncoder::new(Vec::new(), Compression::default());
    compressed.write_all(&rows).unwrap();
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 1]);
    append_chunk(&mut png, b"IHDR", &ihdr);
    if let Some(trns) = trns {
        append_chunk(&mut png, b"tRNS", trns);
    }
    append_chunk(&mut png, b"IDAT", &compressed.finish().unwrap());
    append_chunk(&mut png, b"IEND", &[]);
    png
}

fn source_idat(bytes: &[u8]) -> Vec<u8> {
    let mut offset = 8;
    let mut idat = Vec::new();
    while offset + 12 <= bytes.len() {
        let length = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
        let data = offset + 8..offset + 8 + length;
        if &bytes[offset + 4..offset + 8] == b"IDAT" {
            idat.extend_from_slice(&bytes[data.clone()]);
        }
        offset = data.end + 4;
    }
    idat
}

fn corrupt_chunk_crc(mut bytes: Vec<u8>, target: [u8; 4]) -> Vec<u8> {
    let mut offset = 8;
    while offset + 12 <= bytes.len() {
        let length = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
        let crc_offset = offset + 8 + length;
        if bytes[offset + 4..offset + 8] == target {
            bytes[crc_offset] ^= 0x01;
            return bytes;
        }
        offset = crc_offset + 4;
    }
    panic!(
        "fixture did not contain chunk {}",
        String::from_utf8_lossy(&target)
    );
}

fn make_png(
    width: usize,
    height: usize,
    color_type: PngColorType,
    filtered_rows: &[u8],
    density: Option<(u32, u32)>,
    split_idat: bool,
) -> Vec<u8> {
    let channels = color_type.channels_for_test();
    assert_eq!(filtered_rows.len(), (width * channels + 1) * height);
    let mut compressed = ZlibEncoder::new(Vec::new(), Compression::default());
    compressed.write_all(filtered_rows).unwrap();
    let compressed = compressed.finish().unwrap();
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, color_type as u8, 0, 0, 0]);
    append_chunk(&mut png, b"IHDR", &ihdr);
    if let Some((x, y)) = density {
        let mut phys = Vec::new();
        phys.extend_from_slice(&x.to_be_bytes());
        phys.extend_from_slice(&y.to_be_bytes());
        phys.push(1);
        append_chunk(&mut png, b"pHYs", &phys);
    }
    if split_idat {
        let midpoint = compressed.len() / 2;
        append_chunk(&mut png, b"IDAT", &compressed[..midpoint]);
        append_chunk(&mut png, b"IDAT", &compressed[midpoint..]);
    } else {
        append_chunk(&mut png, b"IDAT", &compressed);
    }
    append_chunk(&mut png, b"IEND", &[]);
    png
}

fn append_chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend_from_slice(&(data.len() as u32).to_be_bytes());
    png.extend_from_slice(kind);
    png.extend_from_slice(data);
    let mut hasher = Hasher::new();
    hasher.update(kind);
    hasher.update(data);
    png.extend_from_slice(&hasher.finalize().to_be_bytes());
}

trait TestColorType {
    fn channels_for_test(self) -> usize;
}

impl TestColorType for PngColorType {
    fn channels_for_test(self) -> usize {
        match self {
            PngColorType::Gray8 => 1,
            PngColorType::Rgb8 => 3,
            PngColorType::Indexed => 1,
            PngColorType::GrayAlpha8 => 2,
            PngColorType::Rgba8 => 4,
        }
    }
}

#[test]
fn combine_packed_admission_preserves_ordinary_limits_and_rejects_keyed_large() {
    use evb_raster_io::{
        read_png_combine_passthrough_or_metadata as read, PngPassthroughOrMetadata,
    };
    let tiny = PassthroughLimits {
        max_pixels: 1,
        max_dimension: u32::MAX,
        ..PASSTHROUGH
    };
    let opaque = encode_variant(
        2,
        1,
        png::ColorType::Grayscale,
        png::BitDepth::One,
        None,
        None,
        &[0x80],
    );
    let PngPassthroughOrMetadata::Passthrough(got) = read(&opaque[..], tiny).unwrap() else {
        panic!("opaque packed bilevel must remain packed");
    };
    assert_eq!((got.width, got.height, got.bit_depth), (2, 1, 1));
    assert_eq!(got.idat, source_idat(&opaque));
    let rgb16 = encode_variant(
        1,
        1,
        png::ColorType::Rgb,
        png::BitDepth::Sixteen,
        None,
        None,
        &[0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc],
    );
    let PngPassthroughOrMetadata::Passthrough(rgb) = read(&rgb16[..], tiny).unwrap() else {
        panic!("RGB16 must remain native");
    };
    assert_eq!((rgb.bit_depth, rgb.color_type), (16, PngColorType::Rgb8));
    assert_eq!(rgb.idat, source_idat(&rgb16));
    let keyed = encode_variant(
        2,
        1,
        png::ColorType::Grayscale,
        png::BitDepth::One,
        None,
        Some(&[0, 0]),
        &[0x80],
    );
    assert!(matches!(
        read(&keyed[..], tiny),
        Err(RasterError::TooLarge(_))
    ));
    for (depth, bytes) in [
        (png::BitDepth::Two, vec![0x60]),
        (png::BitDepth::Four, vec![0x69]),
        (png::BitDepth::Eight, vec![0x61, 0x9e]),
        (png::BitDepth::Sixteen, vec![0x12, 0x34, 0x56, 0x78]),
    ] {
        let input = encode_variant(2, 1, png::ColorType::Grayscale, depth, None, None, &bytes);
        assert!(matches!(
            read(&input[..], tiny),
            Err(RasterError::TooLarge(_))
        ));
    }
    assert!(matches!(
        read_png_passthrough(&opaque[..], tiny),
        Err(RasterError::TooLarge(_))
    ));
    // The source cap is independent of ordinary host density admission.
    for (w, h) in [(12801u32, 40000u32), (1u32, 64 * 1024 * 1024 + 1)] {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut hdr = w.to_be_bytes().to_vec();
        hdr.extend_from_slice(&h.to_be_bytes());
        hdr.extend_from_slice(&[1, 0, 0, 0, 0]);
        append_chunk(&mut png, b"IHDR", &hdr);
        let error = read(
            &png[..],
            PassthroughLimits {
                max_pixels: u64::MAX,
                max_dimension: u32::MAX,
                ..PASSTHROUGH
            },
        )
        .unwrap_err();
        assert!(matches!(error,RasterError::TooLarge(message) if message.contains("512MP/64MiB")));
    }
}
