use evb_scan_cleanup::{
    engine::render::clean_page_with_color, CleanupOptions, LayoutMode, OutputMode,
};
use scan_primitives::{GrayImage, Point, RgbImage};
use zune_jpeg::JpegDecoder;

const W: usize = 600;
const H: usize = 840;
const DEPTH: usize = 66;

// Five-by-seven capitals and digits, with two blank columns between glyphs.
const RUN: [[u8; 7]; 6] = [
    [30, 17, 17, 30, 20, 18, 17],
    [31, 4, 4, 4, 4, 4, 31],
    [17, 17, 17, 17, 17, 10, 4],
    [14, 17, 1, 2, 4, 8, 31],
    [2, 6, 10, 18, 31, 2, 2],
    [31, 1, 2, 4, 8, 8, 8],
];

fn glyph(x: usize, y: usize, lone: bool) -> bool {
    if !(22..43).contains(&y) || x < 225 {
        return false;
    }
    let i = (x - 225) / 21;
    let col = (x - 225) % 21 / 3;
    i < 6 && (!lone || i >= 3) && col < 5 && RUN[i][(y - 22) / 3] & (16 >> col) != 0
}

#[test]
fn printed_heads_and_feet_survive_automatic_crop() {
    let photo = JpegDecoder::new(std::io::Cursor::new(include_bytes!(
        "fixtures/phone-form/photo-soft.jpg"
    )))
    .decode()
    .unwrap();
    let mut table = String::new();
    let mut lost = 0;
    let mut strips = 0;
    for kind in [
        "grey", "colour", "folio", "texture", "faint", "photo", "black", "strip", "noise", "dirty",
    ] {
        for (paper, sigma) in [(225, 2), (240, 4), (250, 6)] {
            for foot in [false, true] {
                let row = |y: usize| if foot { H - 1 - y } else { y };
                let mut gray = GrayImage::new(W, H, 255);
                let mut rgb = Vec::with_capacity(W * H * 3);
                let mut seed = 37u32;
                let mut grain = || {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed >> 24) as i32
                };
                for y in 0..H {
                    for x in 0..W {
                        let d = row(y);
                        let b = if foot { DEPTH.saturating_sub(d + 1) } else { d };
                        let tone = if d >= DEPTH {
                            if (132..708).contains(&y)
                                && (75..525).contains(&x)
                                && y % 23 < 12
                                && x % 13 < 8
                                && x % 71 < 62
                            {
                                35
                            } else {
                                paper
                            }
                        } else {
                            match kind {
                                "black" => 10,
                                "strip" => 136,
                                "noise" => 120 + (grain() - 128) / 3,
                                "dirty"
                                    if d > 58 + x % 7
                                        || (x * 317 + d * 71) % 151 < 3
                                        || (x + 3 * d) % 137 < 2 =>
                                {
                                    paper
                                }
                                "dirty" => 96,
                                "photo" => {
                                    i32::from(photo[3 * ((500 + b * 3) * 1480 + 100 + x * 2)])
                                }
                                _ if glyph(x, b, kind == "folio") => {
                                    if kind == "faint" {
                                        104
                                    } else {
                                        250
                                    }
                                }
                                "texture" => 85 + (((x / 5 + b / 3) % 5) as i32) * 10,
                                "faint" => 164,
                                _ => 80,
                            }
                        };
                        let noise = (grain() + grain() + grain() + grain() - 510) * sigma / 148;
                        let v = (tone + noise).clamp(0, 255) as u8;
                        gray.set(x, y, v);
                        rgb.extend(if kind == "colour" && d < DEPTH && tone == 80 {
                            [v - 30, v + 5, v + 54]
                        } else {
                            [v; 3]
                        });
                    }
                }
                let rgb = RgbImage::from_vec(W, H, rgb).unwrap();
                for output_mode in [OutputMode::Grayscale, OutputMode::Color, OutputMode::Bw] {
                    let options = CleanupOptions {
                        dpi: 150.0,
                        source_dpi: Some(150.0),
                        layout: LayoutMode::Single,
                        output_mode,
                        crop_content: true,
                        match_page_size: false,
                        margins_mm: None,
                        ..Default::default()
                    };
                    let page = clean_page_with_color(&gray, Some(&rgb), &options, 0)
                        .unwrap()
                        .outputs
                        .remove(0);
                    let map = page.metadata.forward_transform.unwrap();
                    let mut samples = [0i64; 2];
                    let mut sum = [0i64; 2];
                    let mut visible = 0;
                    let mut color_sum = [0i64; 2];
                    let mut inside = 0;
                    for b in 0..DEPTH {
                        let y = if foot { H - DEPTH + b } else { b };
                        for x in 0..W {
                            let p = map.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                            let i = usize::from(glyph(x, b, kind == "folio"));
                            let v = if p.x >= 0.0
                                && p.y >= 0.0
                                && p.x < page.image.width() as f64
                                && p.y < page.image.height() as f64
                            {
                                inside += 1;
                                if let Some(rgb) = &page.color_image {
                                    let [r, g, b] =
                                        rgb.get(p.x as usize, p.y as usize).map(i64::from);
                                    color_sum[i] += (77 * r + 150 * g + 29 * b + 128) >> 8;
                                }
                                page.image.get(p.x as usize, p.y as usize)
                            } else {
                                color_sum[i] += 255;
                                255
                            };
                            samples[i] += 1;
                            sum[i] += i64::from(v);
                            visible += usize::from(v < 230);
                        }
                    }
                    let contrast = sum[1] / samples[1] - sum[0] / samples[0];
                    let rgb_contrast = if page.color_image.is_some() {
                        color_sum[1] / samples[1] - color_sum[0] / samples[0]
                    } else {
                        contrast
                    };
                    let extent = 100 * inside / (W * DEPTH);
                    let permille = 1000 * visible / (W * DEPTH);
                    let sign = if kind == "faint" { -1 } else { 1 };
                    if matches!(kind, "grey" | "colour" | "texture" | "faint" | "folio")
                        && (contrast * sign < 50 || rgb_contrast * sign < 50 || extent < 90)
                    {
                        lost += 1;
                    }
                    if matches!(kind, "black" | "strip" | "dirty" | "noise")
                        && visible * 100 > W * DEPTH
                    {
                        strips += 1;
                    }
                    table.push_str(&format!("\n{kind},{paper},{sigma},{foot},{output_mode:?},{extent},{permille},{contrast},{rgb_contrast}"));
                }
            }
        }
    }
    assert_eq!(
        (lost, strips),
        (0, 0),
        "kind,paper,sigma,foot,mode,inside_pct,dark_per_mille,contrast,rgb_contrast{table}"
    );
}
