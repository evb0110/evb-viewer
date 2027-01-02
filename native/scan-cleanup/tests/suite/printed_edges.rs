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

fn assert_printed_edges_kind(kind: &str) {
    let photo = (kind == "photo").then(|| {
        JpegDecoder::new(std::io::Cursor::new(include_bytes!(
            "../fixtures/phone-form/photo-soft.jpg"
        )))
        .decode()
        .unwrap()
    });
    let photo = photo.as_deref().unwrap_or(&[]);
    let mut table = String::new();
    let mut lost = 0;
    let mut strips = 0;
    // Leave a single backing row between reversed type and the paper.
    let printed = |x, b: usize, foot: bool| {
        let b = match (kind, foot) {
            ("near", true) => b + 21,
            ("near", false) => b.saturating_sub(22),
            _ => b,
        };
        glyph(x, b, kind == "folio")
    };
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
                            // Three uneven tongues of paper touch the inner edge.
                            "ramp" if d >= DEPTH - 16 && x % 200 < 8 => paper,
                            "ramp" | "black" => 10,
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
                            "photo" => i32::from(photo[3 * ((500 + b * 3) * 1480 + 100 + x * 2)]),
                            _ if printed(x, b, foot) => {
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
                let mut inside = 0;
                for b in 0..DEPTH {
                    let y = if foot { H - DEPTH + b } else { b };
                    for x in 0..W {
                        let p = map.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                        let i = usize::from(printed(x, b, foot));
                        let v = if p.x >= 0.0
                            && p.y >= 0.0
                            && p.x < page.image.width() as f64
                            && p.y < page.image.height() as f64
                        {
                            inside += 1;
                            // Color rendering deliberately skips the gray twin. Measure
                            // the emitted raster for both print and strip removal.
                            if let Some(rgb) = &page.color_image {
                                let [r, g, b] = rgb.get(p.x as usize, p.y as usize).map(u32::from);
                                ((77 * r + 150 * g + 29 * b + 128) >> 8) as u8
                            } else {
                                page.image.get(p.x as usize, p.y as usize)
                            }
                        } else {
                            255
                        };
                        samples[i] += 1;
                        sum[i] += i64::from(v);
                        visible += usize::from(v < 230);
                    }
                }
                let contrast = sum[1] / samples[1] - sum[0] / samples[0];
                let extent = 100 * inside / (W * DEPTH);
                let permille = 1000 * visible / (W * DEPTH);
                let sign = if kind == "faint" { -1 } else { 1 };
                if matches!(
                    kind,
                    "near" | "grey" | "colour" | "texture" | "faint" | "folio"
                ) && (contrast * sign < 50 || extent < 90)
                {
                    lost += 1;
                }
                if matches!(kind, "ramp" | "black" | "strip" | "dirty" | "noise")
                    && visible * 100 > W * DEPTH
                {
                    strips += 1;
                }
                table.push_str(&format!(
                    "\n{kind},{paper},{sigma},{foot},{output_mode:?},{extent},{permille},{contrast}"
                ));
            }
        }
    }
    eprintln!("kind,paper,sigma,foot,mode,inside_pct,dark_per_mille,contrast{table}");
    assert_eq!((lost, strips), (0, 0), "lost print or retained strips");
}

#[test]
fn printed_heads_and_feet_ramp() {
    assert_printed_edges_kind("ramp");
}

#[test]
fn printed_heads_and_feet_near() {
    assert_printed_edges_kind("near");
}

#[test]
fn printed_heads_and_feet_grey() {
    assert_printed_edges_kind("grey");
}

#[test]
fn printed_heads_and_feet_colour() {
    assert_printed_edges_kind("colour");
}

#[test]
fn printed_heads_and_feet_folio() {
    assert_printed_edges_kind("folio");
}

#[test]
fn printed_heads_and_feet_texture() {
    assert_printed_edges_kind("texture");
}

#[test]
fn printed_heads_and_feet_faint() {
    assert_printed_edges_kind("faint");
}

#[test]
fn printed_heads_and_feet_photo() {
    assert_printed_edges_kind("photo");
}

#[test]
fn printed_heads_and_feet_black() {
    assert_printed_edges_kind("black");
}

#[test]
fn printed_heads_and_feet_strip() {
    assert_printed_edges_kind("strip");
}

#[test]
fn printed_heads_and_feet_noise() {
    assert_printed_edges_kind("noise");
}

#[test]
fn printed_heads_and_feet_dirty() {
    assert_printed_edges_kind("dirty");
}
