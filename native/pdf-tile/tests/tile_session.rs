use std::path::PathBuf;

use evb_native_support::{NativeError, NativeErrorCode};
use evb_pdf_tile::{
    SinglePageSlice, TileBackground, TileSession, MAX_PDF_BYTES, OP_CLOSE, OP_OPEN, OP_RENDER,
    REQUEST_MAGIC, REQUEST_VERSION,
};

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("tests/fixtures/pdf-raster/crop.pdf").is_file() {
            return dir;
        }
        if !dir.pop() {
            panic!(
                "unable to locate repository root from {}",
                env!("CARGO_MANIFEST_DIR")
            );
        }
    }
}

fn read_fixture(rel_path: &str) -> Vec<u8> {
    let path = repo_root().join(rel_path);
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

fn encode_open(pdf: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + pdf.len());
    out.extend_from_slice(REQUEST_MAGIC);
    out.extend_from_slice(&REQUEST_VERSION.to_le_bytes());
    out.extend_from_slice(&OP_OPEN.to_le_bytes());
    out.extend_from_slice(pdf);
    out
}

fn encode_render(width: u32, height: u32, bg: u32, matrix: [f64; 6]) -> Vec<u8> {
    let mut out = Vec::with_capacity(72);
    out.extend_from_slice(REQUEST_MAGIC);
    out.extend_from_slice(&REQUEST_VERSION.to_le_bytes());
    out.extend_from_slice(&OP_RENDER.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&bg.to_le_bytes());
    for v in matrix {
        out.extend_from_slice(&v.to_le_bytes());
    }
    assert_eq!(out.len(), 72);
    out
}

fn encode_close() -> Vec<u8> {
    let mut out = Vec::with_capacity(12);
    out.extend_from_slice(REQUEST_MAGIC);
    out.extend_from_slice(&REQUEST_VERSION.to_le_bytes());
    out.extend_from_slice(&OP_CLOSE.to_le_bytes());
    out
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

fn count_visible(rgba: &[u8]) -> usize {
    rgba.chunks_exact(4).filter(|p| p[3] != 0).count()
}

/// Minimal deterministic PDF builder for synthetic single-page test slices.
struct MiniPdfBuilder {
    objects: Vec<Vec<u8>>,
}

impl MiniPdfBuilder {
    fn new() -> Self {
        Self {
            objects: Vec::new(),
        }
    }

    fn add_obj(&mut self, body: impl AsRef<[u8]>) -> usize {
        self.objects.push(body.as_ref().to_vec());
        self.objects.len()
    }

    fn finish(self, catalog_id: usize) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets = Vec::with_capacity(self.objects.len() + 1);
        offsets.push(0usize);
        for (idx, body) in self.objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
            out.extend_from_slice(body);
            if !body.ends_with(b"\n") {
                out.push(b'\n');
            }
            out.extend_from_slice(b"endobj\n");
        }
        let xref_offset = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root {catalog_id} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                offsets.len()
            )
            .as_bytes(),
        );
        out
    }
}

fn stream_obj(dict_extra: &str, data: &[u8]) -> Vec<u8> {
    let mut obj = format!("<< {dict_extra} /Length {} >>\nstream\n", data.len()).into_bytes();
    obj.extend_from_slice(data);
    obj.extend_from_slice(b"\nendstream");
    obj
}

/// 200x100 PDF with 4 solid quadrants in PDF user space (Y-up):
/// Bottom-left [0..100, 0..50] Red, Bottom-right [100..200, 0..50] Green,
/// Top-left [0..100, 50..100] Blue, Top-right [100..200, 50..100] Yellow.
fn build_four_quadrant_pdf(
    media_box: &str,
    crop_box: Option<&str>,
    rotate: Option<i32>,
) -> Vec<u8> {
    let content = b"1 0 0 rg 0 0 100 50 re f \
                    0 1 0 rg 100 0 100 50 re f \
                    0 0 1 rg 0 50 100 50 re f \
                    1 1 0 rg 100 50 100 50 re f";
    let mut b = MiniPdfBuilder::new();
    let content_id = b.add_obj(stream_obj("", content));
    let mut page_dict = format!(
        "<< /Type /Page /Parent 3 0 R /MediaBox {media_box} /Resources << >> /Contents {content_id} 0 R"
    );
    if let Some(cb) = crop_box {
        page_dict.push_str(&format!(" /CropBox {cb}"));
    }
    if let Some(rot) = rotate {
        page_dict.push_str(&format!(" /Rotate {rot}"));
    }
    page_dict.push_str(" >>");
    let page_id = b.add_obj(page_dict);
    let pages_id = b.add_obj(format!("<< /Type /Pages /Kids [{page_id} 0 R] /Count 1 >>"));
    assert_eq!(pages_id, 3);
    let catalog_id = b.add_obj(format!("<< /Type /Catalog /Pages {pages_id} 0 R >>"));
    b.finish(catalog_id)
}

fn build_semi_transparent_pdf() -> Vec<u8> {
    let content = b"/GS1 gs 1 0 0 rg 20 20 60 60 re f";
    let mut b = MiniPdfBuilder::new();
    let content_id = b.add_obj(stream_obj("", content));
    let page_id = b.add_obj(format!(
        "<< /Type /Page /Parent 3 0 R /MediaBox [0 0 100 100] \
         /Resources << /ExtGState << /GS1 << /Type /ExtGState /ca 0.5 /CA 0.5 >> >> >> \
         /Contents {content_id} 0 R >>"
    ));
    let pages_id = b.add_obj(format!("<< /Type /Pages /Kids [{page_id} 0 R] /Count 1 >>"));
    let catalog_id = b.add_obj(format!("<< /Type /Catalog /Pages {pages_id} 0 R >>"));
    b.finish(catalog_id)
}

fn build_page_with_annotation_pdf() -> Vec<u8> {
    let page_content = b"0 0 1 rg 0 0 40 100 re f";
    let ap_content = b"1 0 0 rg 0 0 35 60 re f";
    let mut b = MiniPdfBuilder::new();
    let content_id = b.add_obj(stream_obj("", page_content));
    let ap_id = b.add_obj(stream_obj(
        "/Type /XObject /Subtype /Form /BBox [0 0 35 60]",
        ap_content,
    ));
    let annot_id = b.add_obj(format!(
        "<< /Type /Annot /Subtype /Square /Rect [60 20 95 80] /F 4 /AP << /N {ap_id} 0 R >> >>"
    ));
    let page_id = b.add_obj(format!(
        "<< /Type /Page /Parent 5 0 R /MediaBox [0 0 100 100] \
         /Resources << >> /Contents {content_id} 0 R /Annots [{annot_id} 0 R] >>"
    ));
    let pages_id = b.add_obj(format!("<< /Type /Pages /Kids [{page_id} 0 R] /Count 1 >>"));
    let catalog_id = b.add_obj(format!("<< /Type /Catalog /Pages {pages_id} 0 R >>"));
    b.finish(catalog_id)
}

/// Build a valid raw DEFLATE stream that expands to `target_zeros` zero bytes using fixed Huffman
/// code (zero literal + length-258 distance-1 repeats), tiny in memory!
fn build_deflate_zero_bomb(target_zeros: usize) -> Vec<u8> {
    struct BitWriter {
        bytes: Vec<u8>,
        acc: u32,
        bits: u32,
    }
    impl BitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                acc: 0,
                bits: 0,
            }
        }
        fn write_lsb(&mut self, val: u32, count: u32) {
            self.acc |= val << self.bits;
            self.bits += count;
            while self.bits >= 8 {
                self.bytes.push((self.acc & 0xff) as u8);
                self.acc >>= 8;
                self.bits -= 8;
            }
        }
        fn write_msb(&mut self, val: u32, count: u32) {
            for shift in (0..count).rev() {
                self.write_lsb((val >> shift) & 1, 1);
            }
        }
        fn finish(mut self) -> Vec<u8> {
            if self.bits > 0 {
                self.bytes.push((self.acc & 0xff) as u8);
            }
            self.bytes
        }
    }

    let mut w = BitWriter::new();
    // Final block (1), fixed Huffman (01 in LSB order = 1).
    w.write_lsb(1, 1);
    w.write_lsb(1, 2);
    // Literal 0 -> fixed Huffman 8-bit code 0b0011_0000 (0x30) MSB-first.
    w.write_msb(0x30, 8);
    let repeats = target_zeros.saturating_sub(1) / 258;
    for _ in 0..repeats {
        // Symbol 285 (length 258) -> fixed Huffman 8-bit code 0b1100_0101 (0xC5) MSB-first.
        w.write_msb(0xC5, 8);
        // Distance code 0 (distance 1) -> 5-bit code 0b00000.
        w.write_msb(0, 5);
    }
    for _ in 0..target_zeros.saturating_sub(1) % 258 {
        w.write_msb(0x30, 8);
    }
    // End of block symbol 256 -> 7-bit code 0b0000000.
    w.write_msb(0, 7);
    w.finish()
}

/// Build an LZW stream (EarlyChange=1) that repeats 'A' (`0x41`) to > `target_bytes` using
/// growing run-length dictionary codes in only a few kilobytes.
fn build_lzw_bomb(target_bytes: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let mut push = |code: u32, width: u32| {
        acc = (acc << width) | code;
        bits += width;
        while bits >= 8 {
            bits -= 8;
            bytes.push(((acc >> bits) & 0xff) as u8);
        }
    };

    let mut total = 0usize;
    while total < target_bytes {
        push(256, 9); // CLEAR
        let mut next_code: u32 = 258;
        push(b'A' as u32, 9);
        total += 1;
        let mut cur_len = 1usize;
        // Emit KwKwK sequence: each code = next_code doubles/grows output by cur_len+1.
        while next_code < 4095 && total < target_bytes {
            let width = if next_code + 1 < 512 {
                9
            } else if next_code + 1 < 1024 {
                10
            } else if next_code + 1 < 2048 {
                11
            } else {
                12
            };
            push(next_code, width);
            cur_len += 1;
            total += cur_len;
            next_code += 1;
        }
    }
    push(257, 12); // EOD
    if bits > 0 {
        bytes.push(((acc << (8 - bits)) & 0xff) as u8);
    }
    bytes
}

#[test]
fn baseline_jpeg_with_separate_component_scans_preserves_color_through_the_last_row() {
    // A 43x49 image, red through row 30 then blue. cjpeg -quality 90 -sample 2x2
    // -optimize -scans with "0; 1; 2;" writes three sequential scans like DjVu
    // print. jpegtran -optimize interleaves the same coefficients for comparison.
    fn render(jpeg: &[u8]) -> Vec<u8> {
        let mut pdf = MiniPdfBuilder::new();
        pdf.add_obj(stream_obj(
            "/Type /XObject /Subtype /Image /Width 43 /Height 49 /BitsPerComponent 8 \
             /ColorSpace /DeviceRGB /Filter /DCTDecode",
            jpeg,
        ));
        pdf.add_obj(stream_obj("", b"q 43 0 0 49 0 0 cm /Img Do Q"));
        pdf.add_obj(
            "<< /Type /Page /Parent 4 0 R /MediaBox [0 0 43 49] /Contents 2 0 R \
             /Resources << /XObject << /Img 1 0 R >> >> >>",
        );
        pdf.add_obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        let catalog = pdf.add_obj("<< /Type /Catalog /Pages 4 0 R >>");
        let mut session = TileSession::new();
        session
            .handle_request(&encode_open(&pdf.finish(catalog)))
            .unwrap();
        session
            .handle_request(&encode_render(43, 49, 1, [1.0, 0.0, 0.0, -1.0, 0.0, 49.0]))
            .unwrap()
    }

    let reference = render(include_bytes!("fixtures/red-blue-interleaved.jpg"));

    for y in [1, 20, 38, 48] {
        let rgb = pixel_at(&reference, 43, 21, y);
        let [r, g, b, a] = rgb;
        assert!(
            a == 255
                && g < 80
                && if y < 31 {
                    r > 190 && b < 70
                } else {
                    b > 190 && r < 70
                },
            "row {y}: {rgb:?}"
        );
    }
    // -restart 2B inserts restart markers. The mixed case additionally
    // uses "0,1; 2;" to put two components together in the first scan.
    for (layout, jpeg) in [
        (
            "planar",
            include_bytes!("fixtures/red-blue-planar.jpg").as_slice(),
        ),
        (
            "restart",
            include_bytes!("fixtures/red-blue-restart.jpg").as_slice(),
        ),
        (
            "mixed",
            include_bytes!("fixtures/red-blue-mixed.jpg").as_slice(),
        ),
    ] {
        let actual = render(jpeg);
        assert_eq!(actual.len(), reference.len());
        let first_diff = actual.iter().zip(&reference).position(|(a, b)| a != b);
        assert_eq!(first_diff, None, "{layout}: first differing RGBA byte");
    }
}

#[test]
fn transforms_crop_rotation_shear_and_translated_tiling() {
    let mut session = TileSession::new();
    let pdf = build_four_quadrant_pdf("[0 0 200 100]", None, None);
    assert!(session
        .handle_request(&encode_open(&pdf))
        .unwrap()
        .is_empty());

    // 1. Standard 1x Y-flipped render
    let full = session
        .handle_request(&encode_render(
            200,
            100,
            0,
            [1.0, 0.0, 0.0, -1.0, 0.0, 100.0],
        ))
        .unwrap();
    assert_eq!(full.len(), 200 * 100 * 4);
    assert_eq!(pixel_at(&full, 200, 50, 25), [0, 0, 255, 255]); // Blue
    assert_eq!(pixel_at(&full, 200, 150, 25), [255, 255, 0, 255]); // Yellow
    assert_eq!(pixel_at(&full, 200, 50, 75), [255, 0, 0, 255]); // Red
    assert_eq!(pixel_at(&full, 200, 150, 75), [0, 255, 0, 255]); // Green

    // 2. Translated tiling: stitch 4 tiles of 100x50 and verify bit-for-bit equality
    for (ty, tile_y) in [(0u32, 0.0), (50u32, 50.0)] {
        for (tx, tile_x) in [(0u32, 0.0), (100u32, 100.0)] {
            let tile = session
                .handle_request(&encode_render(
                    100,
                    50,
                    0,
                    [1.0, 0.0, 0.0, -1.0, -tile_x, 100.0 - tile_y],
                ))
                .unwrap();
            for row in 0..50u32 {
                let full_row = (((ty + row) * 200 + tx) * 4) as usize;
                let tile_row = (row * 100 * 4) as usize;
                assert_eq!(
                    &tile[tile_row..tile_row + 100 * 4],
                    &full[full_row..full_row + 100 * 4],
                    "tile ({tx}, {ty}) row {row} diverged"
                );
            }
        }
    }

    // 3. 90-degree rotation
    let rot90 = session
        .handle_request(&encode_render(100, 200, 0, [0.0, 1.0, 1.0, 0.0, 0.0, 0.0]))
        .unwrap();
    assert_eq!(pixel_at(&rot90, 100, 25, 50), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&rot90, 100, 75, 50), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&rot90, 100, 25, 150), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&rot90, 100, 75, 150), [255, 255, 0, 255]);

    // 4. 45-degree arbitrary rotation
    let angle = std::f64::consts::FRAC_PI_4;
    let (cos, sin) = (angle.cos(), angle.sin());
    let m45 = [
        cos,
        sin,
        sin,
        -cos,
        150.0 - 100.0 * cos - 50.0 * sin,
        150.0 - 100.0 * sin + 50.0 * cos,
    ];
    let rot45 = session
        .handle_request(&encode_render(300, 300, 0, m45))
        .unwrap();
    assert_eq!(pixel_at(&rot45, 300, 5, 5), [0, 0, 0, 0]);
    let bx = (m45[0] * 50.0 + m45[2] * 75.0 + m45[4]).round() as u32;
    let by = (m45[1] * 50.0 + m45[3] * 75.0 + m45[5]).round() as u32;
    assert_eq!(pixel_at(&rot45, 300, bx, by), [0, 0, 255, 255]);

    // 5. Shear transform
    let shear = session
        .handle_request(&encode_render(
            260,
            100,
            0,
            [1.0, 0.0, -0.5, -1.0, 50.0, 100.0],
        ))
        .unwrap();
    assert_eq!(pixel_at(&shear, 260, 10, 90), [0, 0, 0, 0]);
    assert_eq!(pixel_at(&shear, 260, 80, 90), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&shear, 260, 180, 90), [0, 255, 0, 255]);

    // 6. Inverted + rotated CropBox clipping
    let pdf_inv_rot =
        build_four_quadrant_pdf("[-20 -10 220 120]", Some("[160 80 40 20]"), Some(90));
    session.handle_request(&encode_open(&pdf_inv_rot)).unwrap();
    // CropBox normalized is [40..160, 20..80]; Rotate 90 with 10px margin -> 80x140 tile
    let clipped = session
        .handle_request(&encode_render(
            80,
            140,
            0,
            [0.0, 1.0, 1.0, 0.0, -10.0, -30.0],
        ))
        .unwrap();
    assert_eq!(pixel_at(&clipped, 80, 2, 70), [0, 0, 0, 0]);
    assert_eq!(pixel_at(&clipped, 80, 77, 70), [0, 0, 0, 0]);
    assert_eq!(pixel_at(&clipped, 80, 40, 2), [0, 0, 0, 0]);
    assert_eq!(pixel_at(&clipped, 80, 40, 137), [0, 0, 0, 0]);
    assert_eq!(pixel_at(&clipped, 80, 25, 30), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&clipped, 80, 55, 30), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&clipped, 80, 25, 110), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&clipped, 80, 55, 110), [255, 255, 0, 255]);

    // 7. Disjoint CropBox and MediaBox -> blank, no panic
    let pdf_disjoint = build_four_quadrant_pdf("[0 0 100 100]", Some("[150 150 200 200]"), None);
    session.handle_request(&encode_open(&pdf_disjoint)).unwrap();
    let blank = session
        .handle_request(&encode_render(
            100,
            100,
            0,
            [1.0, 0.0, 0.0, -1.0, 0.0, 100.0],
        ))
        .unwrap();
    assert_eq!(count_visible(&blank), 0);
}

#[test]
fn straight_alpha_transparent_vs_opaque_white_and_page_content_only() {
    let mut session = TileSession::new();
    let semi = build_semi_transparent_pdf();
    session.handle_request(&encode_open(&semi)).unwrap();

    // Transparent straight RGBA8
    let trans = session
        .handle_request(&encode_render(
            100,
            100,
            0,
            [1.0, 0.0, 0.0, -1.0, 0.0, 100.0],
        ))
        .unwrap();
    assert_eq!(pixel_at(&trans, 100, 5, 5), [0, 0, 0, 0]);
    let center = pixel_at(&trans, 100, 50, 50);
    assert!(
        center[0] >= 250 && center[1] <= 5 && center[2] <= 5 && (125..=130).contains(&center[3]),
        "expected straight RGBA8 red at ~50% alpha, got {center:?}"
    );

    // Opaque white
    let white = session
        .handle_request(&encode_render(
            100,
            100,
            1,
            [1.0, 0.0, 0.0, -1.0, 0.0, 100.0],
        ))
        .unwrap();
    assert_eq!(pixel_at(&white, 100, 5, 5), [255, 255, 255, 255]);
    let center_w = pixel_at(&white, 100, 50, 50);
    assert_eq!(center_w[0], 255);
    assert!((124..=132).contains(&center_w[1]), "got {center_w:?}");
    assert!((124..=132).contains(&center_w[2]), "got {center_w:?}");
    assert_eq!(center_w[3], 255);
    assert!(white.chunks_exact(4).all(|p| p[3] == 255));

    // Page content ONLY: annotation /AP /N must NEVER be painted
    let annot_pdf = build_page_with_annotation_pdf();
    session.handle_request(&encode_open(&annot_pdf)).unwrap();
    let page_only = session
        .handle_request(&encode_render(
            100,
            100,
            0,
            [1.0, 0.0, 0.0, -1.0, 0.0, 100.0],
        ))
        .unwrap();
    assert_eq!(pixel_at(&page_only, 100, 20, 50), [0, 0, 255, 255]); // page rect
    assert_eq!(pixel_at(&page_only, 100, 75, 50), [0, 0, 0, 0]); // annotation suppressed

    // Repo fixture policy.pdf: blue page rect paints, red annotation streams suppressed
    let policy_pdf = read_fixture("tests/fixtures/pdf-raster/policy.pdf");
    session.handle_request(&encode_open(&policy_pdf)).unwrap();
    let policy_rgba = session
        .handle_request(&encode_render(100, 40, 0, [1.0, 0.0, 0.0, -1.0, 0.0, 40.0]))
        .unwrap();
    let red_px = policy_rgba
        .chunks_exact(4)
        .filter(|p| p[0] > 200 && p[1] < 50 && p[2] < 50 && p[3] > 200)
        .count();
    let blue_px = policy_rgba
        .chunks_exact(4)
        .filter(|p| p[2] > 200 && p[0] < 50 && p[3] > 200)
        .count();
    assert_eq!(red_px, 0, "annotation appearances must not paint");
    assert!(
        blue_px > 100,
        "page content must paint (got {blue_px} blue px)"
    );
}

#[test]
fn realesque_sliced_inputs_and_repo_fixtures() {
    let mut session = TileSession::new();

    // Multi-page repo fixture rejected cleanly
    let two_page = read_fixture("tests/fixtures/electron/document-ops-cleanup-two.pdf");
    let err = session.handle_request(&encode_open(&two_page)).unwrap_err();
    assert_eq!(err.code, NativeErrorCode::InvalidRequest);
    assert!(!session.is_open());

    // Realesque compressed + incremental-update single-page slice
    let base = build_four_quadrant_pdf("[0 0 200 100]", None, None);
    let mut sliced = base.clone();
    let tail = std::str::from_utf8(&base[base.len() - 64..]).unwrap();
    let prev_xref: usize = tail
        .split("startxref")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let obj_off = sliced.len();
    let updated_stream = b"0 0 1 rg 0 0 200 100 re f";
    let obj_bytes = format!(
        "1 0 obj\n<< /Length {} >>\nstream\n{}\nendstream\nendobj\n",
        updated_stream.len(),
        std::str::from_utf8(updated_stream).unwrap()
    );
    sliced.extend_from_slice(obj_bytes.as_bytes());
    let new_xref = sliced.len();
    sliced.extend_from_slice(
        format!(
            "xref\n1 1\n{obj_off:010} 00000 n \n\
             trailer\n<< /Size 5 /Root 4 0 R /Prev {prev_xref} >>\n\
             startxref\n{new_xref}\n%%EOF\n"
        )
        .as_bytes(),
    );
    session.handle_request(&encode_open(&sliced)).unwrap();
    let inc_rgba = session
        .handle_request(&encode_render(
            200,
            100,
            0,
            [1.0, 0.0, 0.0, -1.0, 0.0, 100.0],
        ))
        .unwrap();
    assert_eq!(pixel_at(&inc_rgba, 200, 150, 75), [0, 0, 255, 255]);

    // Committed single-page repository fixtures
    let fixtures: &[(&str, [f64; 6], u32, u32, bool)] = &[
        (
            "tests/fixtures/pdf-raster/crop.pdf",
            [1.0, 0.0, 0.0, -1.0, -16.0, 70.0],
            64,
            60,
            true,
        ),
        (
            "tests/fixtures/pdf-raster/signed-crop.pdf",
            [1.0, 0.0, 0.0, -1.0, -16.0, 70.0],
            64,
            60,
            true,
        ),
        (
            "tests/fixtures/pdf-raster/thin.pdf",
            [1.0, 0.0, 0.0, -1.0, 0.0, 8.0],
            512,
            8,
            false,
        ),
        (
            "tests/fixtures/pdf-raster/large.pdf",
            [1.0, 0.0, 0.0, -1.0, 0.0, 7000.0],
            512,
            512,
            false,
        ),
        (
            "tests/fixtures/pdf-raster/clean160.pdf",
            [1.0, 0.0, 0.0, -1.0, 0.0, 10000.0],
            512,
            512,
            false,
        ),
        (
            "tests/fixtures/pdf-raster/ON-ON-ON.pdf",
            [6.4, 0.0, 0.0, -6.4, 0.0, 64.0],
            64,
            64,
            false,
        ),
        (
            "tests/fixtures/pdf-raster/encrypted.pdf",
            [1.0, 0.0, 0.0, -1.0, 0.0, 128.0],
            128,
            128,
            true,
        ),
        (
            "tests/fixtures/pdf-raster/complex49.pdf",
            [1.0, 0.0, 0.0, -1.0, 0.0, 7000.0],
            512,
            512,
            true,
        ),
        (
            "tests/fixtures/optimize-typeset-photo.pdf",
            [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            512,
            512,
            true,
        ),
        (
            "tests/fixtures/electron/generated-text.pdf",
            [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            512,
            512,
            true,
        ),
        (
            "tests/fixtures/browser/search/mixed-vertical.pdf",
            [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            512,
            512,
            true,
        ),
        (
            "tests/fixtures/browser/rtl-ocr/sources/arabic.pdf",
            [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            512,
            512,
            true,
        ),
        (
            "tests/fixtures/electron/scans/reckendorf-1895-scan-1-page.pdf",
            [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            512,
            512,
            true,
        ),
        (
            "tests/fixtures/electron/pdf-preservation/layers-and-tags.pdf",
            [1.0, 0.0, 0.0, -1.0, 0.0, 256.0],
            256,
            256,
            false,
        ),
        (
            "tests/fixtures/electron/interop/synthetic-annotation-interoperability.pdf",
            [0.5, 0.0, 0.0, -0.5, 0.0, 396.0],
            306,
            396,
            true,
        ),
    ];

    for &(rel_path, matrix, w, h, expect_visible) in fixtures {
        let bytes = read_fixture(rel_path);
        assert!(session
            .handle_request(&encode_open(&bytes))
            .unwrap_or_else(|e| panic!("{rel_path} failed to open: {e}"))
            .is_empty());
        let rgba = session
            .handle_request(&encode_render(w, h, 0, matrix))
            .unwrap_or_else(|e| panic!("{rel_path} failed to render: {e}"));
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        if expect_visible {
            assert!(
                count_visible(&rgba) > 0,
                "{rel_path} unexpectedly rendered 0 visible pixels"
            );
        }
    }

    assert!(session.handle_request(&encode_close()).unwrap().is_empty());
    assert!(!session.is_open());
}

#[test]
fn bounds_malformed_abi_and_clear_old_first() {
    let mut session = TileSession::new();
    let pdf = build_four_quadrant_pdf("[0 0 200 100]", None, None);

    // Binary ABI framing errors
    assert_eq!(
        session.handle_request(&[]).unwrap_err().code,
        NativeErrorCode::InvalidRequest
    );
    assert_eq!(
        session.handle_request(&[0u8; 11]).unwrap_err().code,
        NativeErrorCode::InvalidRequest
    );
    assert_eq!(
        session
            .handle_request(b"EVPX\x01\x00\x00\x00\x03\x00\x00\x00")
            .unwrap_err()
            .code,
        NativeErrorCode::InvalidRequest
    );
    assert_eq!(
        session
            .handle_request(b"EVPT\x02\x00\x00\x00\x03\x00\x00\x00")
            .unwrap_err()
            .code,
        NativeErrorCode::InvalidRequest
    );
    assert_eq!(
        session
            .handle_request(b"EVPT\x01\x00\x00\x00\x09\x00\x00\x00")
            .unwrap_err()
            .code,
        NativeErrorCode::InvalidRequest
    );

    // Op3 trailing byte rejected
    let mut bad_close = encode_close();
    bad_close.push(0);
    assert_eq!(
        session.handle_request(&bad_close).unwrap_err().code,
        NativeErrorCode::InvalidRequest
    );
    // Op3 idempotent when already closed
    assert!(session.handle_request(&encode_close()).unwrap().is_empty());

    // Op2 when closed
    assert_eq!(
        session
            .handle_request(&encode_render(10, 10, 0, [1.0, 0.0, 0.0, -1.0, 0.0, 10.0]))
            .unwrap_err()
            .code,
        NativeErrorCode::InvalidRequest
    );

    // Op1 empty rejected
    assert_eq!(
        session.handle_request(&encode_open(&[])).unwrap_err().code,
        NativeErrorCode::InvalidRequest
    );

    // Op1 > 64 MiB rejected as TooLarge
    let oversized_err = SinglePageSlice::open(vec![0u8; MAX_PDF_BYTES + 1]).unwrap_err();
    assert_eq!(oversized_err.code, NativeErrorCode::TooLarge);

    // Open valid slice, then verify clear-old-first when subsequent Op1 fails!
    session.handle_request(&encode_open(&pdf)).unwrap();
    assert!(session.is_open());
    let bad_open = session
        .handle_request(&encode_open(b"not a pdf"))
        .unwrap_err();
    assert_eq!(bad_open.code, NativeErrorCode::CorruptXref);
    assert!(
        !session.is_open(),
        "failed Op1 must have cleared previous slice first"
    );
    assert_eq!(
        session
            .handle_request(&encode_render(10, 10, 0, [1.0, 0.0, 0.0, -1.0, 0.0, 10.0]))
            .unwrap_err()
            .code,
        NativeErrorCode::InvalidRequest
    );

    // Re-open valid slice to test Op2 bounds & malformed requests
    session.handle_request(&encode_open(&pdf)).unwrap();
    let valid_m = [1.0, 0.0, 0.0, -1.0, 0.0, 100.0];

    // Wrong Op2 length (71 and 73)
    let mut short_render = encode_render(10, 10, 0, valid_m);
    short_render.pop();
    assert_eq!(
        session.handle_request(&short_render).unwrap_err().code,
        NativeErrorCode::InvalidRequest
    );
    let mut long_render = encode_render(10, 10, 0, valid_m);
    long_render.push(0);
    assert_eq!(
        session.handle_request(&long_render).unwrap_err().code,
        NativeErrorCode::InvalidRequest
    );

    // Invalid background flag
    assert_eq!(
        session
            .handle_request(&encode_render(10, 10, 2, valid_m))
            .unwrap_err()
            .code,
        NativeErrorCode::InvalidRequest
    );

    // Paint all the way to each rasterizer boundary, including the valid
    // taller-than-wide range, before checking the first unsupported sizes.
    for (w, h) in [(65_408, 4), (4, 65_532)] {
        let matrix = [
            f64::from(w) / 200.,
            0.,
            0.,
            -f64::from(h) / 100.,
            0.,
            f64::from(h),
        ];
        let pixels = session
            .handle_request(&encode_render(w, h, 0, matrix))
            .unwrap();
        assert_eq!(pixel_at(&pixels, w, w - 1, h - 1), [0, 255, 0, 255]);
    }
    for (w, h) in [
        (0, 64),
        (64, 0),
        (65_409, 4),
        (4, 65_533),
        (65_536, 1),
        (1, 65_536),
    ] {
        assert_eq!(
            session
                .handle_request(&encode_render(w, h, 0, valid_m))
                .unwrap_err()
                .code,
            NativeErrorCode::InvalidRequest
        );
    }

    // Hard 4,000,000 px ceiling
    for (w, h) in [(2001, 2000), (2048, 2048)] {
        assert_eq!(
            session
                .handle_request(&encode_render(w, h, 0, valid_m))
                .unwrap_err()
                .code,
            NativeErrorCode::TooLarge
        );
    }

    // Exact 4,000,000 px tile succeeds, then shrinking to small tile reuses session cleanly
    let exact_4mp = session
        .handle_request(&encode_render(
            2000,
            2000,
            0,
            [10.0, 0.0, 0.0, -20.0, 0.0, 2000.0],
        ))
        .unwrap();
    assert_eq!(exact_4mp.len(), 4_000_000 * 4);
    assert_eq!(pixel_at(&exact_4mp, 2000, 500, 500), [0, 0, 255, 255]);
    let shrunk = session
        .handle_request(&encode_render(
            32,
            32,
            1,
            [0.16, 0.0, 0.0, -0.32, 0.0, 32.0],
        ))
        .unwrap();
    assert_eq!(shrunk.len(), 32 * 32 * 4);
    assert!(shrunk.chunks_exact(4).all(|p| p[3] == 255));

    // Non-finite and singular matrices
    for bad_m in [
        [f64::NAN, 0.0, 0.0, 1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0, f64::INFINITY, 0.0, 0.0],
        [0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        [1.0, 0.0, 2.0, 0.0, 0.0, 0.0],
        [1.0, 2.0, 2.0, 4.0, 5.0, 6.0],
    ] {
        assert_eq!(
            session
                .handle_request(&encode_render(16, 16, 0, bad_m))
                .unwrap_err()
                .code,
            NativeErrorCode::InvalidRequest
        );
    }
}

#[test]
fn decompression_and_resource_work_caps_reject_bombs_before_decode() {
    let mut session = TileSession::new();

    // 1. Oversized 20000x20000 (400MP) Image XObject rejected pre-decode
    {
        let content = b"q 100 0 0 100 0 0 cm /Im1 Do Q";
        let mut b = MiniPdfBuilder::new();
        let c_id = b.add_obj(stream_obj("", content));
        let img_id = b.add_obj(stream_obj(
            "/Type /XObject /Subtype /Image /Width 20000 /Height 20000 /ColorSpace /DeviceGray /BitsPerComponent 8",
            &[0u8; 4],
        ));
        let p_id = b.add_obj(format!(
            "<< /Type /Page /Parent 4 0 R /MediaBox [0 0 100 100] \
             /Resources << /XObject << /Im1 {img_id} 0 R >> >> /Contents {c_id} 0 R >>"
        ));
        let ps_id = b.add_obj(format!("<< /Type /Pages /Kids [{p_id} 0 R] /Count 1 >>"));
        let cat_id = b.add_obj(format!("<< /Type /Catalog /Pages {ps_id} 0 R >>"));
        let pdf = b.finish(cat_id);
        let err = session.handle_request(&encode_open(&pdf)).unwrap_err();
        assert_eq!(err.code, NativeErrorCode::TooLarge);
    }

    // 2. FlateDecode content stream bomb (17 MiB zeros compressed into ~17 KiB!)
    {
        let bomb = build_deflate_zero_bomb(17 * 1024 * 1024);
        assert!(bomb.len() < 128 * 1024);
        let mut b = MiniPdfBuilder::new();
        let c_id = b.add_obj(stream_obj("/Filter /FlateDecode", &bomb));
        let p_id = b.add_obj(format!(
            "<< /Type /Page /Parent 3 0 R /MediaBox [0 0 100 100] /Resources << >> /Contents {c_id} 0 R >>"
        ));
        let ps_id = b.add_obj(format!("<< /Type /Pages /Kids [{p_id} 0 R] /Count 1 >>"));
        let cat_id = b.add_obj(format!("<< /Type /Catalog /Pages {ps_id} 0 R >>"));
        let pdf = b.finish(cat_id);
        let err = session.handle_request(&encode_open(&pdf)).unwrap_err();
        assert_eq!(err.code, NativeErrorCode::TooLarge);
    }

    // 3. 1x1 Image XObject hiding a 65 MiB FlateDecode bomb
    {
        let bomb = build_deflate_zero_bomb(65 * 1024 * 1024);
        let mut b = MiniPdfBuilder::new();
        let c_id = b.add_obj(stream_obj("", b"q 10 0 0 10 0 0 cm /Im1 Do Q"));
        let img_id = b.add_obj(stream_obj(
            "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
            &bomb,
        ));
        let p_id = b.add_obj(format!(
            "<< /Type /Page /Parent 4 0 R /MediaBox [0 0 100 100] \
             /Resources << /XObject << /Im1 {img_id} 0 R >> >> /Contents {c_id} 0 R >>"
        ));
        let ps_id = b.add_obj(format!("<< /Type /Pages /Kids [{p_id} 0 R] /Count 1 >>"));
        let cat_id = b.add_obj(format!("<< /Type /Catalog /Pages {ps_id} 0 R >>"));
        let pdf = b.finish(cat_id);
        let err = session.handle_request(&encode_open(&pdf)).unwrap_err();
        assert_eq!(err.code, NativeErrorCode::TooLarge);
    }

    // 4. RunLengthDecode content bomb (>16 MiB)
    {
        // Each [129, 0x20] pair emits 128 space bytes; 140_000 pairs = 17.92 MiB in 280 KiB
        let mut rle = Vec::with_capacity(140_000 * 2 + 1);
        for _ in 0..140_000 {
            rle.push(129);
            rle.push(b' ');
        }
        rle.push(128);
        let mut b = MiniPdfBuilder::new();
        let c_id = b.add_obj(stream_obj("/Filter /RunLengthDecode", &rle));
        let p_id = b.add_obj(format!(
            "<< /Type /Page /Parent 3 0 R /MediaBox [0 0 100 100] /Resources << >> /Contents {c_id} 0 R >>"
        ));
        let ps_id = b.add_obj(format!("<< /Type /Pages /Kids [{p_id} 0 R] /Count 1 >>"));
        let cat_id = b.add_obj(format!("<< /Type /Catalog /Pages {ps_id} 0 R >>"));
        let pdf = b.finish(cat_id);
        let err = session.handle_request(&encode_open(&pdf)).unwrap_err();
        assert_eq!(err.code, NativeErrorCode::TooLarge);
    }

    // 5. LzwDecode content bomb (>16 MiB)
    {
        let lzw = build_lzw_bomb(17 * 1024 * 1024);
        assert!(lzw.len() < 128 * 1024);
        let mut b = MiniPdfBuilder::new();
        let c_id = b.add_obj(stream_obj("/Filter /LZWDecode", &lzw));
        let p_id = b.add_obj(format!(
            "<< /Type /Page /Parent 3 0 R /MediaBox [0 0 100 100] /Resources << >> /Contents {c_id} 0 R >>"
        ));
        let ps_id = b.add_obj(format!("<< /Type /Pages /Kids [{p_id} 0 R] /Count 1 >>"));
        let cat_id = b.add_obj(format!("<< /Type /Catalog /Pages {ps_id} 0 R >>"));
        let pdf = b.finish(cat_id);
        let err = session.handle_request(&encode_open(&pdf)).unwrap_err();
        assert_eq!(err.code, NativeErrorCode::TooLarge);
    }

    // 6. Chained expanding filters [/FlateDecode /FlateDecode] rejected
    {
        let mut b = MiniPdfBuilder::new();
        let c_id = b.add_obj(stream_obj("/Filter [/FlateDecode /FlateDecode]", b"abc"));
        let p_id = b.add_obj(format!(
            "<< /Type /Page /Parent 3 0 R /MediaBox [0 0 100 100] /Resources << >> /Contents {c_id} 0 R >>"
        ));
        let ps_id = b.add_obj(format!("<< /Type /Pages /Kids [{p_id} 0 R] /Count 1 >>"));
        let cat_id = b.add_obj(format!("<< /Type /Catalog /Pages {ps_id} 0 R >>"));
        let pdf = b.finish(cat_id);
        let err = session.handle_request(&encode_open(&pdf)).unwrap_err();
        assert_eq!(err.code, NativeErrorCode::TooLarge);
    }

    // 7. External stream /F rejected
    {
        let mut b = MiniPdfBuilder::new();
        let c_id = b.add_obj(stream_obj("/F (file:///etc/passwd)", b""));
        let p_id = b.add_obj(format!(
            "<< /Type /Page /Parent 3 0 R /MediaBox [0 0 100 100] /Resources << >> /Contents {c_id} 0 R >>"
        ));
        let ps_id = b.add_obj(format!("<< /Type /Pages /Kids [{p_id} 0 R] /Count 1 >>"));
        let cat_id = b.add_obj(format!("<< /Type /Catalog /Pages {ps_id} 0 R >>"));
        let pdf = b.finish(cat_id);
        let err = session.handle_request(&encode_open(&pdf)).unwrap_err();
        assert_eq!(err.code, NativeErrorCode::InvalidRequest);
    }

    // 8. Excessive Form XObject nesting depth (>16) rejected
    {
        let mut b = MiniPdfBuilder::new();
        let mut prev_id = b.add_obj(stream_obj(
            "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << >>",
            b"",
        ));
        for _ in 0..18 {
            let dict = format!(
                "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /XObject << /F {prev_id} 0 R >> >>"
            );
            prev_id = b.add_obj(stream_obj(&dict, b"/F Do"));
        }
        let c_id = b.add_obj(stream_obj("", b"/F Do"));
        let pages_id_expected = prev_id + 3;
        let p_id = b.add_obj(format!(
            "<< /Type /Page /Parent {pages_id_expected} 0 R /MediaBox [0 0 100 100] \
             /Resources << /XObject << /F {prev_id} 0 R >> >> /Contents {c_id} 0 R >>"
        ));
        let ps_id = b.add_obj(format!("<< /Type /Pages /Kids [{p_id} 0 R] /Count 1 >>"));
        assert_eq!(ps_id, pages_id_expected);
        let cat_id = b.add_obj(format!("<< /Type /Catalog /Pages {ps_id} 0 R >>"));
        let pdf = b.finish(cat_id);
        let err = session.handle_request(&encode_open(&pdf)).unwrap_err();
        assert_eq!(err.code, NativeErrorCode::TooLarge);
    }

    // 9. Direct SinglePageSlice API works cleanly too
    let pdf = build_four_quadrant_pdf("[0 0 200 100]", None, None);
    let mut slice = SinglePageSlice::open(pdf).unwrap();
    let rgba = slice
        .render_tile(
            20,
            10,
            TileBackground::OpaqueWhite,
            [0.1, 0.0, 0.0, -0.1, 0.0, 10.0],
        )
        .unwrap();
    assert_eq!(rgba.len(), 20 * 10 * 4);
    assert!(rgba.chunks_exact(4).all(|p| p[3] == 255));
}

#[test]
fn high_resolution_fax_scans_require_a_single_mask_free_grayscale_draw() {
    const FAX: &str = "/Width 8000 /Height 10000 /ColorSpace /DeviceGray \
        /BitsPerComponent 1 /Filter /CCITTFaxDecode \
        /DecodeParms << /K -1 /BlackIs1 true /Columns 8000 /EndOfBlock false >>";
    let open = |image: &str, content: &str, resources: &str| {
        let mut pdf = MiniPdfBuilder::new();
        // Group 4 vertical-0 per row repeats the white reference line. BlackIs1
        // gives black samples, distinguishable from the white tile backdrop.
        pdf.add_obj(stream_obj(
            &format!("/Type /XObject /Subtype /Image {image}"),
            &[255; 1250],
        ));
        pdf.add_obj(stream_obj("", content.as_bytes()));
        pdf.add_obj(format!(
            "<< /Type /Page /Parent 4 0 R /MediaBox [0 0 80 100] /Contents 2 0 R \
            /Resources << /XObject << /Scan 1 0 R >> {resources} >> >>"
        ));
        pdf.add_obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        let catalog = pdf.add_obj("<< /Type /Catalog /Pages 4 0 R >>");
        SinglePageSlice::open(pdf.finish(catalog))
    };
    let draw = "q 80 0 0 100 0 0 cm /Scan Do Q";
    let mut slice = open(FAX, draw, "").unwrap();
    let rgba = slice
        .render_tile(
            80,
            100,
            TileBackground::OpaqueWhite,
            [1., 0., 0., -1., 0., 100.],
        )
        .unwrap();
    assert_eq!(pixel_at(&rgba, 80, 40, 50), [0, 0, 0, 255]);
    // Only the dictionary paired with the fax filter sets its Columns. A
    // null entry there selects the default 1728, even after another filter.
    let array = "/Width 8 /Height 60000 /Filter [/ASCIIHexDecode /CCITTFaxDecode] \
        /DecodeParms [<< /Columns 90000 >> << /Columns 8 >>]";
    open(array, draw, "").unwrap();
    for image in [
        array
            .replace("90000", "8")
            .replace("<< /Columns 8 >>]", "null]"),
        FAX.replace("/Height 10000", "/Height 10001"),
        FAX.replace("DeviceGray", "DeviceRGB"),
        FAX.replace("Component 1", "Component 8"),
        FAX.replace("CCITTFaxDecode", "FlateDecode"),
        FAX.replace("CCITTFaxDecode", "JBIG2Decode"),
        FAX.replace("/Columns 8000", "/Columns 8100"),
        format!("{FAX} /Mask [0 0]"),
        format!("{FAX} /ImageMask true"),
        format!("{FAX} /Decode [0.2 0.8]"),
        "/Width 1 /Height 60000 /Filter /CCITTFaxDecode /DecodeParms << /Columns 5000 >>".into(),
        "/Width 1 /Height 60000 /Filter /CCITTFaxDecode".into(),
    ] {
        assert_eq!(
            open(&image, draw, "").unwrap_err().code,
            NativeErrorCode::TooLarge,
            "{image}"
        );
    }
    for (body, resources) in [
        ("/Scan Do /Scan Do", ""),
        ("BI /W 1 /H 1 /CS /G /BPC 8 ID x EI /Scan Do", ""),
        (
            draw,
            "/ExtGState << /GS << /TR [/Identity /Identity /Identity /Identity] >> >>",
        ),
        (draw, "/Font << /F << /Subtype /Type3 >> >>"),
    ] {
        assert_eq!(
            open(FAX, body, resources).unwrap_err().code,
            NativeErrorCode::TooLarge
        );
    }
}

#[test]
fn jbig2_checks_bitmap_size_from_the_codec_and_charges_shared_globals() {
    let open = |width: u32, height: u32, stripe: Option<u32>, globals: &[u8]| {
        // A PageInformation segment followed, for an unknown height, by EndOfStripe.
        let mut data = vec![0, 0, 0, 1, 48, 0, 1, 0, 0, 0, 19];
        data.extend(width.to_be_bytes());
        data.extend(height.to_be_bytes());
        data.extend([0; 8]);
        data.extend([5, 0, 0]); // lossless, black default pixel
        if let Some(last_row) = stripe {
            data.extend([0, 0, 0, 2, 50, 0, 1, 0, 0, 0, 4]);
            data.extend(last_row.to_be_bytes());
        }
        let mut pdf = MiniPdfBuilder::new();
        pdf.add_obj(stream_obj("/Filter /FlateDecode", globals));
        pdf.add_obj(stream_obj(
            "/Type /XObject /Subtype /Image /Width 100 /Height 100 /ColorSpace /DeviceGray \
             /BitsPerComponent 1 /Filter [/JBIG2Decode] /DecodeParms [<< /JBIG2Globals 1 0 R >>]",
            &data,
        ));
        pdf.add_obj(stream_obj("", b"q 100 0 0 100 0 0 cm /Scan Do Q"));
        pdf.add_obj(
            "<< /Type /Page /Parent 5 0 R /MediaBox [0 0 100 100] /Contents 3 0 R \
            /Resources << /XObject << /Scan 2 0 R >> >> >>",
        );
        pdf.add_obj("<< /Type /Pages /Kids [4 0 R] /Count 1 >>");
        let catalog = pdf.add_obj("<< /Type /Catalog /Pages 5 0 R >>");
        SinglePageSlice::open(pdf.finish(catalog))
    };
    let empty = miniz_oxide::deflate::compress_to_vec_zlib(&[], 1);
    let mut page = open(100, 100, None, &empty).unwrap();
    let tile = page
        .render_tile(
            100,
            100,
            TileBackground::OpaqueWhite,
            [1., 0., 0., -1., 0., 100.],
        )
        .unwrap();
    assert_eq!(pixel_at(&tile, 100, 50, 50), [0, 0, 0, 255]);
    for result in [
        open(20_000, 20_000, None, &empty),
        open(20_000, u32::MAX, Some(19_999), &empty),
        open(100, 100, None, &build_deflate_zero_bomb(17 * 1024 * 1024)),
    ] {
        assert_eq!(result.unwrap_err().code, NativeErrorCode::TooLarge);
    }
}

fn scan_page(
    objects: &[&[u8]],
    streams: &[&str],
    resources: &str,
) -> Result<SinglePageSlice, NativeError> {
    let mut pdf = MiniPdfBuilder::new();
    for object in objects {
        pdf.add_obj(object);
    }
    let refs: Vec<_> = streams
        .iter()
        .map(|body| {
            let id = pdf.add_obj(stream_obj("", body.as_bytes()));
            format!("{id} 0 R")
        })
        .collect();
    let contents = if refs.len() == 1 {
        refs[0].clone()
    } else {
        format!("[{}]", refs.join(" "))
    };
    let parent = pdf.objects.len() + 2;
    let page = pdf.add_obj(format!(
        "<< /Type /Page /Parent {parent} 0 R /MediaBox [0 0 100 100] /Contents {contents} /Resources << {resources} >> >>"
    ));
    let pages = pdf.add_obj(format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    let catalog = pdf.add_obj(format!("<< /Type /Catalog /Pages {pages} 0 R >>"));
    SinglePageSlice::open(pdf.finish(catalog))
}

fn scan_image(dictionary: &str, data: &[u8]) -> Vec<u8> {
    stream_obj(
        &format!("/Type /XObject /Subtype /Image {dictionary}"),
        data,
    )
}

#[test]
fn large_flate_rgb_scans_require_exact_shape_and_single_direct_draw() {
    use NativeErrorCode::TooLarge;
    use TileBackground::{OpaqueWhite, Transparent};
    const IMG: &str = "/Width 5000 /Height 5000 /ColorSpace /DeviceRGB /BitsPerComponent 8";
    const DRAW: &str = "q 100 0 0 100 0 0 cm /Scan Do Q";
    const DP: &str = "<< /Predictor 15 /Colors 3 /BitsPerComponent 8 /Columns 5000 >>";
    let base = format!("{IMG} /Filter /FlateDecode");
    let png = format!("{base} /DecodeParms {DP}");
    let tiff = format!("{IMG} /Decode [0 1 0 1 0 1] /Filter [/FlateDecode] /DecodeParms [<< /Predictor 2 /Colors 3 /Columns 5000 >>]");
    let open = |d: &str, b: &[u8], body: &str, res: &str| {
        let x = format!("/XObject << /Scan 1 0 R >> {res}");
        scan_page(&[&scan_image(d, b)], &[body], &x)
    };
    let bad = |d: &str, b: &[u8]| assert_eq!(open(d, b, DRAW, "").unwrap_err().code, TooLarge);
    let z = build_deflate_zero_bomb;
    let (plain, png_data) = (z(75_000_000), z(75_005_000));
    let (cap_32m, under_64m) = (z(8000 * 4000 * 3), z(60_000_000));
    // Positive: plain, TIFF2 array, PNG15, inverted /Decode, and 32 MP cap all render.
    let inv = format!("{png} /Decode [1 0 1 0 1 0]");
    let cap = "/Width 8000 /Height 4000 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter [/FlateDecode] /DecodeParms [null]";
    for (tag, d, b, bg, want) in [
        ("plain", base.as_str(), &plain, OpaqueWhite, [0, 0, 0, 255]),
        ("tiff2", &tiff, &plain, OpaqueWhite, [0, 0, 0, 255]),
        ("png15", &png, &png_data, OpaqueWhite, [0, 0, 0, 255]),
        ("inv", &inv, &png_data, Transparent, [255, 255, 255, 255]),
        ("32MP", cap, &cap_32m, OpaqueWhite, [0, 0, 0, 255]),
    ] {
        let mut s = open(d, b, DRAW, "").unwrap_or_else(|e| panic!("{tag}: {e}"));
        let rgba = s.render_tile(100, 100, bg, [1., 0., 0., -1., 0., 100.]);
        assert_eq!(pixel_at(&rgba.unwrap(), 100, 50, 50), want, "{tag}");
    }
    // Ordinary <=64 MiB keeps existing behavior (repeated draw, undersized, DefaultRGB).
    let def_rgb = "/ColorSpace << /DefaultRGB [/CalRGB << /WhitePoint [1 1 1] >>] >>";
    let mid = base.replace("5000 /Color", "4000 /Color");
    open(&mid, &under_64m, "/Scan Do /Scan Do", def_rgb).unwrap();
    open(&base, &z(1024), "/Scan Do /Scan Do", "").unwrap();
    // Exact shape (>64 MiB), over-32 MP cap, and >u16::MAX image axis.
    let over_cap = base.replace("5000 /Height 5000", "8000 /Height 4001");
    let wide = base.replace("5000 /Height 5000", "65536 /Height 400");
    bad(&png, &plain);
    for (d, n) in [
        (base.as_str(), 75_000_001),
        (base.as_str(), 74_999_999),
        (&png, 75_005_001),
        (&png, 75_004_999),
        (&over_cap, 8000 * 4001 * 3),
        (&wide, 65_536 * 400 * 3),
    ] {
        bad(d, &z(n));
    }
    // Masks, colorspaces, BPC, aliases, filter chains, Decode, and malformed predictors.
    for extra in [
        "/Mask [0 0 0 0 0 0]",
        "/ImageMask true",
        "/SMaskInData 0",
        "/F /FlateDecode",
        "/DP << /Predictor 1 >>",
        "/W 5000",
        "/Decode [0.1 0.9 0 1 0 1]",
        "/Decode [0 1 1 0 0 1]",
        "/DecodeParms << /Predictor 1 /Colors 4 >>",
    ] {
        bad(&format!("{base} {extra}"), &plain);
    }
    for (from, to) in [
        ("DeviceRGB", "RGB"),
        ("/DeviceRGB", "[/DeviceRGB]"),
        ("/DeviceRGB", "[/CalRGB << /WhitePoint [1 1 1] >>]"),
        ("DeviceRGB", "DeviceCMYK"),
        ("Component 8", "Component 16"),
        ("FlateDecode", "Fl"),
        ("/FlateDecode", "[/Fl]"),
        ("/FlateDecode", "[/Crypt /FlateDecode]"),
        ("/FlateDecode", "[/Bogus /FlateDecode]"),
    ] {
        bad(&base.replace(from, to), &plain);
    }
    bad(&tiff.replace(">>]", ">> null]"), &plain);
    bad(&tiff.replace("/Colors 3 ", ""), &plain);
    let hex = plain.iter().map(|b| format!("{b:02X}")).collect::<String>();
    let asc = base.replace("/FlateDecode", "[/ASCIIHexDecode /FlateDecode]");
    bad(&asc, hex.as_bytes());
    bad(&format!("{base} /DecodeParms [{DP}]"), &png_data);
    for (from, to) in [
        ("/Filter /FlateDecode", "/Filter [/FlateDecode]"),
        ("/Colors 3", "/Colors 1"),
        ("8 /Columns", "16 /Columns"),
        ("8 /Columns", "/Bad /Columns"),
        ("/Columns 5000", "/Columns 4999"),
        ("/Predictor 15", "/Predictor 9"),
    ] {
        bad(&png.replace(from, to), &png_data);
    }
    // Ordinary opacity is fine. A transfer function may require separate
    // channel buffers, and a pattern or Type 3 glyph could paint the scan again.
    open(&base, &plain, DRAW, "/ExtGState << /GS << /ca 0.5 >> >>").unwrap();
    for (body, res) in [
        ("/Scan Do /Scan Do", ""),
        ("", ""),
        ("BI /W 1 /H 1 /CS /G /BPC 8 ID x EI /Scan Do", ""),
        (DRAW, def_rgb),
        (
            DRAW,
            "/ExtGState << /GS << /TR [/Identity /Identity /Identity /Identity] >> >>",
        ),
        (DRAW, "/Pattern << /P << >> >>"),
        (DRAW, "/Font << /F << /Subtype /Type3 >> >>"),
    ] {
        assert_eq!(open(&base, &plain, body, res).unwrap_err().code, TooLarge);
    }
    // A tiny sibling is allowed. A nested scan, a mask or >128 MiB in total is not.
    let (large, mid_img) = (scan_image(&base, &plain), scan_image(&mid, &under_64m));
    let g1 = "/Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8";
    let form_d = "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << /XObject << /Scan 1 0 R >> >>";
    let (tiny, form) = (scan_image(g1, &[255]), stream_obj(form_d, DRAW.as_bytes()));
    let smask = scan_image(&format!("{base} /SMask 1 0 R"), &plain);
    scan_page(
        &[&large, &tiny],
        &[DRAW],
        "/XObject << /Scan 1 0 R /Extra 2 0 R >>",
    )
    .unwrap();
    for (objs, body, xobj) in [
        ([&large[..], &form], "/F Do", "/F 2 0 R"),
        ([&tiny[..], &smask], DRAW, "/Scan 2 0 R"),
        ([&large[..], &mid_img], DRAW, "/Scan 1 0 R /Extra 2 0 R"),
    ] {
        let r = scan_page(&objs, &[body], &format!("/XObject << {xobj} >>"));
        assert_eq!(r.unwrap_err().code, TooLarge, "{xobj}");
    }
}

#[test]
fn large_flate_scans_preserve_icc_color_and_charge_overlays_per_draw() {
    const DRAW: &str = "q 100 0 0 100 0 0 cm /Scan Do Q";
    const SINGLE: &str = "/XObject << /Scan 1 0 R >>";
    const PROFILED: &str = "/XObject << /Scan 2 0 R >>";
    const CMYK: &str = "/Width 6000 /Height 4000 /ColorSpace /DeviceCMYK /BitsPerComponent 8 /Filter /FlateDecode /Decode [1 0 1 0 1 0 1 0]";
    const PREDICTOR: &str = "/DecodeParms << /Predictor 15 /Colors 4 /Columns 6000 >>";
    let zeros = build_deflate_zero_bomb;
    let pixels = |objects: &[&[u8]], streams: &[&str], resources: &str| {
        scan_page(objects, streams, resources)
            .unwrap()
            .render_tile(
                100,
                100,
                TileBackground::OpaqueWhite,
                [1., 0., 0., -1., 0., 100.],
            )
            .unwrap()
    };
    let reject = |objects: &[&[u8]], body: &str, resources: &str| {
        assert_eq!(
            scan_page(objects, &[body], resources).unwrap_err().code,
            NativeErrorCode::TooLarge,
            "{body} {resources}"
        );
    };
    // The same inverted samples must produce the same pixels at 4x4 and at the 96M sample limit.
    let small = scan_image(
        &CMYK.replace("6000 /Height 4000", "4 /Height 4"),
        &zeros(64),
    );
    let expected = pixels(&[&small], &[DRAW], SINGLE);
    assert_ne!(pixel_at(&expected, 100, 50, 50), [255, 255, 255, 255]);
    let large = scan_image(CMYK, &zeros(96_000_000));
    assert_eq!(pixels(&[&large], &[DRAW], SINGLE), expected);

    let profile = stream_obj("/N 4 /Alternate /DeviceCMYK", &[]);
    let png = format!("{CMYK} {PREDICTOR}").replace("/DeviceCMYK", "[/ICCBased 1 0 R]");
    let png_data = zeros(96_004_000);
    let profiled = scan_image(&png, &png_data);
    assert_eq!(pixels(&[&profile, &profiled], &[DRAW], PROFILED), expected);
    for descriptor in [
        "/N 3 /Alternate /DeviceRGB",
        "/N 4 /Alternate /DeviceRGB",
        "/N 4 /Range [0 1 0 1 0 1 1 0]",
    ] {
        reject(&[&stream_obj(descriptor, &[]), &profiled], DRAW, PROFILED);
    }
    for size in [96_003_999, 96_004_001] {
        reject(&[&profile, &scan_image(&png, &zeros(size))], DRAW, PROFILED);
    }
    let too_tall = scan_image(&CMYK.replace("4000", "4001"), &zeros(6000 * 4001 * 4));
    reject(&[&too_tall], DRAW, SINGLE);
    reject(
        &[&large],
        DRAW,
        &format!("{SINGLE} /ColorSpace << /DefaultCMYK /DeviceCMYK >>"),
    );
    reject(
        &[&large],
        "/Scan Do /Alias Do",
        "/XObject << /Scan 1 0 R /Alias 1 0 R >>",
    );

    let rgb = scan_image(
        "/Width 8000 /Height 4000 /ColorSpace /Profile /BitsPerComponent 8 /Filter /FlateDecode",
        &zeros(96_000_000),
    );
    let rgb_profile = stream_obj("/N 3 /Alternate /DeviceRGB", &[]);
    let named = format!("{PROFILED} /ColorSpace << /Profile [/ICCBased 1 0 R] >>");
    assert_eq!(
        pixel_at(&pixels(&[&rgb_profile, &rgb], &[DRAW], &named), 100, 50, 50),
        [0, 0, 0, 255]
    );

    // Each draw costs 1 MP for the stamp and another 1 MP for its soft mask.
    let mask = scan_image(
        "/Width 1000 /Height 1000 /ColorSpace /DeviceGray /BitsPerComponent 8",
        &vec![180; 1_000_000],
    );
    let stamp = scan_image(
        "/Width 1000 /Height 1000 /ColorSpace /DeviceRGB /BitsPerComponent 8 /SMask 2 0 R",
        &vec![200; 3_000_000],
    );
    let resources =
        "/XObject << /Scan 1 0 R /Stamp 3 0 R >> /ExtGState << /Half << /ca 0.5 /SMask /None >> >>";
    let overlay = "q 20 0 0 20 0 0 cm /Stamp Do Q q /Half gs 1 0 0 rg 50 50 30 30 re f Q";
    let mixed = |scan: &[u8]| pixels(&[scan, &mask, &stamp], &[DRAW, overlay, overlay], resources);
    let actual = mixed(&large);
    assert_eq!(actual, mixed(&small));
    assert_ne!(
        pixel_at(&actual, 100, 10, 90),
        pixel_at(&expected, 100, 10, 90)
    );
    assert_ne!(
        pixel_at(&actual, 100, 60, 40),
        pixel_at(&expected, 100, 60, 40)
    );
    reject(
        &[&large, &mask, &stamp],
        "/Scan Do /Stamp Do /Stamp Do /Stamp Do",
        resources,
    );
}

/// Assert that stitching a `grid_x x grid_y` tile grid produces pixels matching a single
/// full-page render within `max_diff` LSBs per channel (0 = bit-exact).
fn assert_tiled_matches_full(
    slice: &mut SinglePageSlice,
    full_w: u32,
    full_h: u32,
    grid_x: u32,
    grid_y: u32,
    bg: TileBackground,
    full_matrix: [f64; 6],
    max_diff: u8,
    label: &str,
) {
    assert_eq!(full_w % grid_x, 0);
    assert_eq!(full_h % grid_y, 0);
    let tw = full_w / grid_x;
    let th = full_h / grid_y;

    let full = slice.render_tile(full_w, full_h, bg, full_matrix).unwrap();
    let mut worst_diff = 0u8;
    let mut worst_pos = (0u32, 0u32);

    for gy in 0..grid_y {
        for gx in 0..grid_x {
            let tx = gx * tw;
            let ty = gy * th;
            let tile_matrix = [
                full_matrix[0],
                full_matrix[1],
                full_matrix[2],
                full_matrix[3],
                full_matrix[4] - f64::from(tx),
                full_matrix[5] - f64::from(ty),
            ];
            let tile = slice.render_tile(tw, th, bg, tile_matrix).unwrap();
            for row in 0..th {
                for col in 0..tw {
                    let tp = pixel_at(&tile, tw, col, row);
                    let fp = pixel_at(&full, full_w, tx + col, ty + row);
                    for ch in 0..4 {
                        let d = tp[ch].abs_diff(fp[ch]);
                        if d > worst_diff {
                            worst_diff = d;
                            worst_pos = (tx + col, ty + row);
                        }
                    }
                }
            }
        }
    }

    assert!(
        worst_diff <= max_diff,
        "{label}: stitched tiles diverged from full render by {worst_diff} LSB (max allowed {max_diff}) at {:?}",
        worst_pos
    );
}

#[test]
fn multi_tile_roi_matches_full_render_across_bilevel_rgb_masks_jpeg_and_transforms() {
    use TileBackground::{OpaqueWhite, Transparent};

    // 1. 1-bit bilevel Flate (normal [0 1], inverted [1 0], custom [0.2 0.8]) at 1:1, zoomed-out, rotated, sheared, reflected.
    {
        let w = 240u32;
        let h = 160u32;
        let row_bytes = (w / 8) as usize;
        let mut raw = vec![0u8; row_bytes * h as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                // Non-trivial diagonal stripes + checkerboard pattern.
                let bit = (((x + y) / 7) ^ ((x / 19) + (y / 13))) & 1;
                if bit != 0 {
                    raw[y * row_bytes + (x / 8)] |= 0x80 >> (x & 7);
                }
            }
        }
        let flate = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 1);

        for (tag, decode_attr) in [
            ("bilevel-default", ""),
            ("bilevel-inverted", "/Decode [1 0]"),
            ("bilevel-custom", "/Decode [0.2 0.8]"),
        ] {
            let img = scan_image(
                &format!(
                    "/Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 \
                     /Filter /FlateDecode /Interpolate true {decode_attr}"
                ),
                &flate,
            );
            let mut slice = scan_page(
                &[&img],
                &[&format!("q {w} 0 0 {h} 0 0 cm /Im Do Q")],
                "/XObject << /Im 1 0 R >>",
            )
            .unwrap();
            // Override MediaBox? `scan_page` uses [0 0 100 100]; test both clipped CropBox and full transform!
            // 1:1 zoom (100x100 clipped to MediaBox)
            assert_tiled_matches_full(
                &mut slice,
                100,
                100,
                4,
                4,
                OpaqueWhite,
                [1.0, 0.0, 0.0, -1.0, 0.0, 100.0],
                0,
                &format!("{tag}-1x"),
            );
            // Zoomed-out 0.4x (downscale ROI path)
            assert_tiled_matches_full(
                &mut slice,
                80,
                80,
                4,
                4,
                OpaqueWhite,
                [0.4, 0.0, 0.0, -0.4, 10.0, 60.0],
                1,
                &format!("{tag}-0.4x"),
            );
            // 90-degree rotation
            assert_tiled_matches_full(
                &mut slice,
                100,
                100,
                2,
                2,
                OpaqueWhite,
                [0.0, 0.8, 0.8, 0.0, 10.0, 10.0],
                1,
                &format!("{tag}-rot90"),
            );
            // Arbitrary 35-degree rotation
            let a = 35.0_f64.to_radians();
            let (c, s) = (a.cos() * 0.7, a.sin() * 0.7);
            assert_tiled_matches_full(
                &mut slice,
                120,
                120,
                3,
                3,
                Transparent,
                [c, s, s, -c, 25.0, 85.0],
                1,
                &format!("{tag}-rot35"),
            );
            // Shear + horizontal reflection
            assert_tiled_matches_full(
                &mut slice,
                120,
                100,
                3,
                2,
                Transparent,
                [-0.6, 0.0, -0.25, -0.7, 95.0, 85.0],
                1,
                &format!("{tag}-shear-reflect"),
            );
        }
    }

    // 2. 8-bit RGB Flate (plain, inverted Decode, PNG predictor) across 4x4 tiles.
    {
        let w = 160u32;
        let h = 160u32;
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                rgb.push(((x * 255) / w) as u8);
                rgb.push(((y * 255) / h) as u8);
                rgb.push((((x ^ y) * 3) & 0xff) as u8);
            }
        }
        let flate = miniz_oxide::deflate::compress_to_vec_zlib(&rgb, 1);
        for (tag, extra) in [("rgb-plain", ""), ("rgb-inverted", "/Decode [1 0 1 0 1 0]")] {
            let img = scan_image(
                &format!(
                    "/Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8 \
                     /Filter /FlateDecode /Interpolate true {extra}"
                ),
                &flate,
            );
            let mut slice = scan_page(
                &[&img],
                &["q 100 0 0 100 0 0 cm /Im Do Q"],
                "/XObject << /Im 1 0 R >>",
            )
            .unwrap();
            // 1:1 (scale 1.6x upscaling into 160x160 -> exact 1:1 with source pixels)
            assert_tiled_matches_full(
                &mut slice,
                160,
                160,
                4,
                4,
                OpaqueWhite,
                [1.6, 0.0, 0.0, -1.6, 0.0, 160.0],
                0,
                &format!("{tag}-1x"),
            );
            // Downscale 0.5x into 80x80 across 4x4 tiles
            assert_tiled_matches_full(
                &mut slice,
                80,
                80,
                4,
                4,
                OpaqueWhite,
                [0.8, 0.0, 0.0, -0.8, 0.0, 80.0],
                0,
                &format!("{tag}-down0.5x"),
            );
        }
    }

    // 3. Soft-masked RGB image (same-size SMask + mismatched-size SMask + Matte + ColorKey Mask).
    {
        let w = 96u32;
        let h = 96u32;
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        let mut smask_same = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                rgb.push(((x * 2) & 0xff) as u8);
                rgb.push(((y * 2) & 0xff) as u8);
                rgb.push(180);
                smask_same.push((((x + y) * 255) / (w + h)) as u8);
            }
        }
        let smask_half = vec![140u8; 48 * 48];

        // 3a. Same-size SMask
        let mask_obj = scan_image(
            "/Width 96 /Height 96 /ColorSpace /DeviceGray /BitsPerComponent 8",
            &smask_same,
        );
        let img_obj = scan_image(
            "/Width 96 /Height 96 /ColorSpace /DeviceRGB /BitsPerComponent 8 /SMask 1 0 R /Interpolate true",
            &rgb,
        );
        let mut slice = scan_page(
            &[&mask_obj, &img_obj],
            &["q 100 0 0 100 0 0 cm /Im Do Q"],
            "/XObject << /Im 2 0 R >>",
        )
        .unwrap();
        assert_tiled_matches_full(
            &mut slice,
            64,
            64,
            4,
            4,
            Transparent,
            [0.64, 0.0, 0.0, -0.64, 0.0, 64.0],
            1,
            "smask-same-downscale",
        );

        // 3b. Mismatched-size SMask (48x48 mask on 96x96 RGB)
        let mask_half_obj = scan_image(
            "/Width 48 /Height 48 /ColorSpace /DeviceGray /BitsPerComponent 8",
            &smask_half,
        );
        let img_mismatch = scan_image(
            "/Width 96 /Height 96 /ColorSpace /DeviceRGB /BitsPerComponent 8 /SMask 1 0 R",
            &rgb,
        );
        let mut slice = scan_page(
            &[&mask_half_obj, &img_mismatch],
            &["q 100 0 0 100 0 0 cm /Im Do Q"],
            "/XObject << /Im 2 0 R >>",
        )
        .unwrap();
        assert_tiled_matches_full(
            &mut slice,
            64,
            64,
            4,
            4,
            Transparent,
            [0.64, 0.0, 0.0, -0.64, 0.0, 64.0],
            1,
            "smask-mismatch-downscale",
        );

        // 3c. Color-key mask
        let img_ck = scan_image(
            "/Width 96 /Height 96 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Mask [0 40 0 40 170 190]",
            &rgb,
        );
        let mut slice = scan_page(
            &[&img_ck],
            &["q 100 0 0 100 0 0 cm /Im Do Q"],
            "/XObject << /Im 1 0 R >>",
        )
        .unwrap();
        assert_tiled_matches_full(
            &mut slice,
            96,
            96,
            4,
            4,
            Transparent,
            [0.96, 0.0, 0.0, -0.96, 0.0, 96.0],
            0,
            "color-key-mask",
        );
    }

    // 4. Baseline JPEG fixture across 4x4 tiles at 1x, 0.5x, 2x, and 45-deg rotation.
    {
        let jpeg = include_bytes!("fixtures/red-blue-interleaved.jpg");
        let img = scan_image(
            "/Width 43 /Height 49 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode /Interpolate true",
            jpeg,
        );
        let mut slice = scan_page(
            &[&img],
            &["q 100 0 0 100 0 0 cm /Im Do Q"],
            "/XObject << /Im 1 0 R >>",
        )
        .unwrap();
        assert_tiled_matches_full(
            &mut slice,
            80,
            80,
            4,
            4,
            OpaqueWhite,
            [0.8, 0.0, 0.0, -0.8, 0.0, 80.0],
            0,
            "jpeg-upscale-4x4",
        );
        assert_tiled_matches_full(
            &mut slice,
            32,
            32,
            4,
            4,
            OpaqueWhite,
            [0.32, 0.0, 0.0, -0.32, 0.0, 32.0],
            1,
            "jpeg-downscale-4x4",
        );
        let a = std::f64::consts::FRAC_PI_4;
        let (c, s) = (a.cos() * 0.6, a.sin() * 0.6);
        assert_tiled_matches_full(
            &mut slice,
            96,
            96,
            3,
            3,
            OpaqueWhite,
            [c, s, s, -c, 20.0, 76.0],
            1,
            "jpeg-rot45-3x3",
        );
    }

    // 5. JBIG2 image across 4x4 tiles (downscale + 1:1).
    {
        let mut jbig2 = vec![0, 0, 0, 1, 48, 0, 1, 0, 0, 0, 19];
        jbig2.extend(128u32.to_be_bytes());
        jbig2.extend(128u32.to_be_bytes());
        jbig2.extend([0; 8]);
        jbig2.extend([5, 0, 0]);
        let img = scan_image(
            "/Width 128 /Height 128 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode",
            &jbig2,
        );
        let mut slice = scan_page(
            &[&img],
            &["q 100 0 0 100 0 0 cm /Im Do Q"],
            "/XObject << /Im 1 0 R >>",
        )
        .unwrap();
        assert_tiled_matches_full(
            &mut slice,
            64,
            64,
            4,
            4,
            OpaqueWhite,
            [0.64, 0.0, 0.0, -0.64, 0.0, 64.0],
            0,
            "jbig2-4x4",
        );
    }

    // 6. Real scanned + dense-text repo fixtures: 4x4 tile stitching matches full render.
    for (rel_path, w, h, matrix) in [
        (
            "tests/fixtures/electron/scans/reckendorf-1895-scan-1-page.pdf",
            256u32,
            256u32,
            [0.5, 0.0, 0.0, -0.5, 0.0, 396.0],
        ),
        (
            "tests/fixtures/electron/generated-text.pdf",
            256u32,
            256u32,
            [0.5, 0.0, 0.0, -0.5, 0.0, 396.0],
        ),
        (
            "tests/fixtures/optimize-typeset-photo.pdf",
            256u32,
            256u32,
            [0.5, 0.0, 0.0, -0.5, 0.0, 396.0],
        ),
    ] {
        let bytes = read_fixture(rel_path);
        let mut slice = SinglePageSlice::open(bytes).unwrap();
        assert_tiled_matches_full(&mut slice, w, h, 4, 4, OpaqueWhite, matrix, 1, rel_path);
    }
}
