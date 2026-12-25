//! Made-up documents for the long jobs: every page is different.

pub struct Rng(pub u64);
impl Rng {
    pub fn random(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: u64) -> usize {
        ((self.random() >> 16) % n) as usize
    }
}

fn pdf(content: &[u8], image: Option<(&str, &[u8])>) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut at = Vec::new();
    let mut put = |out: &mut Vec<u8>, head: String, stream: Option<&[u8]>| {
        at.push(out.len());
        out.extend(format!("{} 0 obj\n{head}", at.len()).bytes());
        if let Some(data) = stream {
            out.extend(b"\nstream\n");
            out.extend(data);
            out.extend(b"\nendstream");
        }
        out.extend(b"\nendobj\n");
    };
    let x = if image.is_some() {
        "/XObject<</I 6 0 R>>"
    } else {
        ""
    };
    put(&mut out, "<</Type/Catalog/Pages 2 0 R>>".into(), None);
    put(&mut out, "<</Type/Pages/Count 1/Kids[3 0 R]>>".into(), None);
    put(
        &mut out,
        format!(
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 595 842]/Contents 4 0 R/Resources<</Font<</F 5 0 R>>{x}>>>>"
        ),
        None,
    );
    put(
        &mut out,
        format!("<</Length {}>>", content.len()),
        Some(content),
    );
    put(
        &mut out,
        "<</Type/Font/Subtype/Type1/BaseFont/Times-Roman>>".into(),
        None,
    );
    if let Some((dict, data)) = image {
        put(
            &mut out,
            format!("<<{dict}/Length {}>>", data.len()),
            Some(data),
        );
    }
    let start = out.len();
    let n = at.len() + 1;
    out.extend(format!("xref\n0 {n}\n0000000000 65535 f \n").bytes());
    for a in at {
        out.extend(format!("{a:010} 00000 n \n").bytes());
    }
    out.extend(format!("trailer<</Size {n}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n").bytes());
    out
}

pub fn text_page(number: u64) -> Vec<u8> {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ (number + 1));
    let mut c = format!("BT /F 11 Tf 14 TL 50 790 Td (Page {number})Tj T*");
    for _ in 0..52 {
        c.push_str(" (");
        for _ in 0..14 {
            for _ in 0..2 + rng.below(7) {
                c.push((b'a' + rng.below(26) as u8) as char);
            }
            c.push(' ');
        }
        c.push_str(")Tj T*");
    }
    c.push_str(" ET");
    pdf(c.as_bytes(), None)
}

pub const SCAN: (usize, usize) = (4960, 7016);

/// One bit, 600 dpi, about as many black runs as a page of a book.
pub fn scan_page(number: u64) -> Vec<u8> {
    let mut rng = Rng(0xD1B5_4A32_D192_ED03 ^ (number + 1));
    let (w, h) = SCAN;
    let stride = w.div_ceil(8);
    let mut bits = vec![0xFFu8; stride * h];
    let mut letters = Vec::new();
    for _ in 0..40 {
        let mut rows = [0u64; 64];
        for _ in 0..4 {
            let (mut x, mut y) = (rng.below(40) as i64, rng.below(56) as i64);
            let (dx, dy) = [(1, 0), (0, 1), (1, 1), (-1, 1)][rng.below(4)];
            for _ in 0..40 {
                if (0..48).contains(&x) && (0..64).contains(&y) {
                    rows[y as usize] |= 0x3F << x;
                }
                x += dx;
                y += dy;
            }
        }
        letters.push(rows);
    }
    for line in 0..60 {
        for column in 0..70 {
            if rng.below(6) == 0 {
                continue;
            }
            let letter = letters[rng.below(40)];
            for (y, row) in letter.iter().enumerate() {
                for x in 0..56 {
                    if row >> x & 1 == 1 {
                        let (px, py) = (450 + column * 58 + x, 400 + line * 104 + y);
                        bits[py * stride + px / 8] &= !(0x80 >> (px % 8));
                    }
                }
            }
        }
    }
    let dict = format!(
        "/Type/XObject/Subtype/Image/Width {w}/Height {h}/BitsPerComponent 1/ColorSpace/DeviceGray"
    );
    pdf(b"q 595 0 0 842 0 0 cm /I Do Q", Some((&dict, &bits)))
}
