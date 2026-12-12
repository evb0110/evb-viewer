//! Times the image codecs on real scans:
//! `cargo run --release -p evb-image-codecs --example codec_microbench [rounds]`.
//!
//! Inputs are a 736x1155 color page scan and a 1065x2375 grayscale text scan,
//! thresholded for the bilevel encoder and re-encoded as BMP, GIF and WebP.

use std::hint::black_box;
use std::io::Cursor;
use std::time::Instant;

use evb_image_codecs::{bilevel, bmp, gif_codec, jpeg, webp};
use zune_jpeg::zune_core::{colorspace::ColorSpace, options::DecoderOptions};
use zune_jpeg::JpegDecoder;

const COLOR_SCAN: &[u8] = include_bytes!("../tests/fixtures/prym-p00063-color-scan.jpg");
const TEXT_SCAN: &[u8] =
    include_bytes!("../../../tests/fixtures/electron/latin-ligatures/missale-1835-urbanus.jpg");
const MAX_PIXELS: u64 = 1 << 28;

fn decode(bytes: &[u8], color_space: ColorSpace) -> (Vec<u8>, u32, u32) {
    let mut decoder = JpegDecoder::new_with_options(
        Cursor::new(bytes),
        DecoderOptions::default().jpeg_set_out_colorspace(color_space),
    );
    let pixels = decoder.decode().unwrap();
    let (width, height) = decoder.dimensions().unwrap();
    (pixels, width as u32, height as u32)
}

fn time(name: &str, rounds: usize, mut run: impl FnMut()) {
    run();
    let mut samples: Vec<f64> = (0..rounds)
        .map(|_| {
            let start = Instant::now();
            run();
            start.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    samples.sort_by(f64::total_cmp);
    println!(
        "{name:<34} median {:>8.3} ms  min {:>8.3} ms",
        samples[samples.len() / 2],
        samples[0]
    );
}

/// Packs gray pixels below `threshold` as black bits, MSB first.
fn threshold(gray: &[u8], width: usize, threshold: u8) -> Vec<u8> {
    let stride = width.div_ceil(8);
    let height = gray.len() / width;
    let mut rows = vec![0u8; stride * height];
    for (y, row) in gray.chunks_exact(width).enumerate() {
        for (x, &value) in row.iter().enumerate() {
            if value < threshold {
                rows[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    rows
}

/// The page tiled two by two, the size of a 400 dpi scan.
fn tile_2x2(gray: &[u8], width: usize) -> Vec<u8> {
    let mut tiled = Vec::with_capacity(gray.len() * 4);
    for _ in 0..2 {
        for row in gray.chunks_exact(width) {
            tiled.extend_from_slice(row);
            tiled.extend_from_slice(row);
        }
    }
    tiled
}

fn bitfields_bmp(rgb: &[u8], width: u32, height: u32, bits: u16) -> Vec<u8> {
    let (compression, masks): (u32, &[u32]) = if bits == 16 {
        (3, &[0xf800, 0x07e0, 0x001f])
    } else {
        (6, &[0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0xff00_0000])
    };
    let bytes_per_pixel = usize::from(bits / 8);
    let stride = (width as usize * bytes_per_pixel).div_ceil(4) * 4;
    let data_offset = 14 + 40 + masks.len() * 4;
    let mut out = Vec::new();
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((data_offset + stride * height as usize) as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(data_offset as u32).to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(-(height as i32)).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(&compression.to_le_bytes());
    out.extend_from_slice(&((stride * height as usize) as u32).to_le_bytes());
    out.extend_from_slice(&[0; 16]);
    for mask in masks {
        out.extend_from_slice(&mask.to_le_bytes());
    }
    for (y, row) in rgb.chunks_exact(width as usize * 3).enumerate() {
        let start = out.len();
        for (x, pixel) in row.chunks_exact(3).enumerate() {
            let [r, g, b] = [pixel[0], pixel[1], pixel[2]].map(u32::from);
            if bits == 16 {
                let word = ((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3);
                out.extend_from_slice(&(word as u16).to_le_bytes());
            } else {
                // A soft alpha ramp so every pixel composites over white.
                let alpha = 128 + ((x + y) % 128) as u32;
                out.extend_from_slice(&((alpha << 24) | (r << 16) | (g << 8) | b).to_le_bytes());
            }
        }
        out.resize(start + stride, 0);
    }
    out
}

fn palette_gif(rgb: &[u8], width: u32, height: u32) -> Vec<u8> {
    // 3-3-2 palette; index 255 is transparent.
    let palette: Vec<u8> = (0..=255u32)
        .flat_map(|index| {
            [
                ((index >> 5) * 255 / 7) as u8,
                (((index >> 2) & 7) * 255 / 7) as u8,
                ((index & 3) * 255 / 3) as u8,
            ]
        })
        .collect();
    let indices: Vec<u8> = rgb
        .chunks_exact(3)
        .map(|pixel| (pixel[0] & 0xe0) | ((pixel[1] >> 3) & 0x1c) | (pixel[2] >> 6))
        .collect();
    let mut out = Vec::new();
    {
        let mut encoder =
            gif::Encoder::new(&mut out, width as u16, height as u16, &palette).unwrap();
        let frame = gif::Frame {
            width: width as u16,
            height: height as u16,
            transparent: Some(255),
            buffer: indices.into(),
            ..gif::Frame::default()
        };
        encoder.write_frame(&frame).unwrap();
    }
    out
}

fn rgba_webp(rgb: &[u8], width: u32, height: u32) -> Vec<u8> {
    let rgba: Vec<u8> = rgb
        .chunks_exact(3)
        .enumerate()
        .flat_map(|(index, pixel)| [pixel[0], pixel[1], pixel[2], 128 + (index % 128) as u8])
        .collect();
    let mut out = Vec::new();
    image_webp::WebPEncoder::new(&mut out)
        .encode(&rgba, width, height, image_webp::ColorType::Rgba8)
        .unwrap();
    out
}

fn main() {
    let rounds = std::env::args()
        .nth(1)
        .map_or(15, |value| value.parse().unwrap());
    let (color, color_w, color_h) = decode(COLOR_SCAN, ColorSpace::RGB);
    let (gray, gray_w, gray_h) = decode(TEXT_SCAN, ColorSpace::Luma);
    let gray_jpeg = jpeg::encode_pixels_as_jpeg(&gray, gray_w, gray_h, 1, 90)
        .unwrap()
        .0;

    time("jpeg recompress color->gray 1/2", rounds, || {
        black_box(
            jpeg::recompress_jpeg_with_options(
                COLOR_SCAN,
                color_w / 2,
                color_h / 2,
                75,
                MAX_PIXELS,
                true,
            )
            .unwrap(),
        );
    });
    time("jpeg recompress color 1/2", rounds, || {
        black_box(
            jpeg::recompress_jpeg_with_options(
                COLOR_SCAN,
                color_w / 2,
                color_h / 2,
                75,
                MAX_PIXELS,
                false,
            )
            .unwrap(),
        );
    });
    time("jpeg recompress gray 1/2", rounds, || {
        black_box(
            jpeg::recompress_jpeg_with_options(
                &gray_jpeg,
                gray_w / 2,
                gray_h / 2,
                75,
                MAX_PIXELS,
                false,
            )
            .unwrap(),
        );
    });
    time("resize rgb 736x1155 -> 300x471", rounds, || {
        black_box(jpeg::resize_pixels(&color, color_w, color_h, 3, 300, 471, MAX_PIXELS).unwrap());
    });
    time("resize gray 1065x2375 -> 710x1583", rounds, || {
        black_box(jpeg::resize_pixels(&gray, gray_w, gray_h, 1, 710, 1583, MAX_PIXELS).unwrap());
    });

    let bilevel = threshold(&gray, gray_w as usize, 128);
    time("ccitt g4 encode 1065x2375", rounds, || {
        black_box(bilevel::encode_ccitt_g4(&bilevel, gray_w, gray_h).unwrap());
    });
    let large = threshold(&tile_2x2(&gray, gray_w as usize), gray_w as usize * 2, 128);
    time("ccitt g4 encode 2130x4750", rounds, || {
        black_box(bilevel::encode_ccitt_g4(&large, gray_w * 2, gray_h * 2).unwrap());
    });

    let bmp16 = bitfields_bmp(&color, color_w, color_h, 16);
    time("bmp 565 bitfields decode", rounds, || {
        black_box(bmp::decode_bmp(&bmp16, MAX_PIXELS).unwrap());
    });
    let bmp32 = bitfields_bmp(&color, color_w, color_h, 32);
    time("bmp argb bitfields decode", rounds, || {
        black_box(bmp::decode_bmp(&bmp32, MAX_PIXELS).unwrap());
    });
    let gif = palette_gif(&color, color_w, color_h);
    time("gif decode", rounds, || {
        black_box(gif_codec::decode_gif(&gif, MAX_PIXELS).unwrap());
    });
    let webp_rgba = rgba_webp(&color, color_w, color_h);
    time("webp rgba decode", rounds, || {
        black_box(webp::decode_webp(&webp_rgba, MAX_PIXELS).unwrap());
    });
}
