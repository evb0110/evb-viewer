//! A01. Freeze the page masks and PDF transforms of one pane, in device pixels.
//! Rendering from its private working snapshot leaves UI chrome, selection handles,
//! and the other panes out of the captured image.
use super::{Source, snapshot};
use crate::{
    engine::{self, Error, Reply},
    jobs::Stop,
    session::{Session, TileRequest},
};
use image::{ImageEncoder, RgbaImage, codecs::png::PngEncoder};
use std::time::{Duration, Instant};

// Bounds the offscreen RGBA capture buffer to at most 8192x8192x4 = 256 MiB,
// covering 5K, 6K, and 8K HiDPI viewports without risking runaway allocation.
const MAX_EDGE: i64 = 8192;
// Caps the encoded PNG payload handed to the macOS pasteboard or agent API (128 MiB).
const MAX_PNG: usize = 128 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Page {
    pub number: u32,
    /// Left, top, right and bottom of this page, relative to the viewport.
    pub bounds: [i64; 4],
    pub matrix: [f64; 6],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    bounds: [i64; 4],
    pieces: Vec<Page>,
}

impl Plan {
    pub fn freeze(
        [left, top, right, bottom]: [i64; 4],
        pages: impl Iterator<Item = Page>,
    ) -> Result<Option<Self>, Error> {
        let mut bounds = [right, bottom, left, top];
        let mut pieces = Vec::new();
        for page in pages {
            let [x, y, r, b] = page.bounds;
            let [l, t, r, b] = [x.max(left), y.max(top), r.min(right), b.min(bottom)];
            if l >= r || t >= b {
                continue;
            }
            pieces.push(page);
            bounds = [
                bounds[0].min(l),
                bounds[1].min(t),
                bounds[2].max(r),
                bounds[3].max(b),
            ];
        }
        if pieces.is_empty() {
            return Ok(None);
        }
        if bounds[2] - bounds[0] > MAX_EDGE || bounds[3] - bounds[1] > MAX_EDGE {
            return Err(
                Error::new("size", "Select a smaller region (8192 px per side)")
                    .with_reason(crate::engine::UserReason::CapturePixels(MAX_EDGE as usize)),
            );
        }
        Ok(Some(Self { bounds, pieces }))
    }

    pub fn render(&self, source: &Source, tile_size: u32, stop: &Stop) -> Result<Captured, Error> {
        let snapshot = source.snapshot(stop)?;
        let pdf = &snapshot.inputs[0];
        let mut session = Session::open(pdf.clone(), engine::file_revision(pdf)?)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        if !matches!(receive(&mut session, stop, deadline)?, Reply::Opened) {
            return Err(Error::new("protocol", "Expected a PDF"));
        }
        let [left, top, right, bottom] = self.bounds;
        let mut image = RgbaImage::new((right - left) as u32, (bottom - top) as u32);
        let mut generation = 0;
        for piece in &self.pieces {
            let [x, y, r, b] = piece.bounds;
            // Use the same grid as the viewport. A differently clipped transform can
            // change antialiasing even when the translation is an integer.
            let visible = [left - x, top - y, right - x, bottom - y];
            for [tx, ty, width, height] in
                crate::tiles::grid((r - x) as u32, (b - y) as u32, visible, tile_size)
            {
                snapshot::check(stop)?;
                let mut matrix = piece.matrix;
                matrix[4] -= f64::from(tx);
                matrix[5] -= f64::from(ty);
                generation += 1;
                session.render(TileRequest {
                    generation,
                    page: piece.number,
                    matrix,
                    width,
                    height,
                    preview: false,
                    view: None,
                    opaque: true,
                    slice: serde_json::json!({"intent":"display"}),
                })?;
                let tile = match receive(&mut session, stop, deadline)? {
                    Reply::Tile(tile) => tile,
                    Reply::PartialTile(_) => {
                        return Err(Error::new(
                            "damaged-image",
                            "A picture on the page misses rows",
                        ));
                    }
                    _ => return Err(Error::new("protocol", "Expected a page region")),
                };
                if (tile.generation, tile.width, tile.height) != (generation, width, height) {
                    return Err(Error::new("protocol", "Unexpected page region"));
                }
                let x = x + i64::from(tx);
                let y = y + i64::from(ty);
                let start = x.max(left);
                let end = (x + i64::from(width)).min(right);
                let len = 4 * (end - start) as usize;
                for row in y.max(top)..(y + i64::from(height)).min(bottom) {
                    let dst = 4 * ((row - top) * i64::from(image.width()) + start - left) as usize;
                    let src = 4 * ((row - y) * i64::from(width) + start - x) as usize;
                    image.as_mut()[dst..dst + len].copy_from_slice(&tile.pixels[src..src + len]);
                }
            }
        }
        session.close()?;
        snapshot::check(stop)?;
        Ok(Captured { image })
    }
}

fn receive(session: &mut Session, stop: &Stop, deadline: Instant) -> Result<Reply, Error> {
    while Instant::now() < deadline {
        snapshot::check(stop)?;
        if let Some(reply) = session.next(Duration::from_millis(80)) {
            return match reply? {
                Reply::Failed { error, .. } => Err(error),
                reply => Ok(reply),
            };
        }
    }
    Err(Error::new(
        "timeout",
        "The page region took too long to render",
    ))
}

struct BoundedVec {
    bytes: Vec<u8>,
    max_len: usize,
    exceeded: bool,
}

impl std::io::Write for BoundedVec {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.bytes.len().saturating_add(buf.len()) > self.max_len {
            self.exceeded = true;
            return Err(std::io::Error::other("png size limit exceeded"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub struct Captured {
    pub image: RgbaImage,
}

impl Captured {
    pub fn into_png(self) -> Result<Vec<u8>, Error> {
        self.into_png_with_limit(MAX_PNG)
    }

    fn into_png_with_limit(self, max_png: usize) -> Result<Vec<u8>, Error> {
        let mut writer = BoundedVec {
            bytes: Vec::new(),
            max_len: max_png,
            exceeded: false,
        };
        let encode = PngEncoder::new(&mut writer).write_image(
            &self.image,
            self.image.width(),
            self.image.height(),
            image::ExtendedColorType::Rgba8,
        );
        if writer.exceeded {
            let limit_mib = (max_png >> 20).max(1);
            return Err(Error::new(
                "size",
                format!("Select a smaller region ({limit_mib} MiB PNG limit)"),
            )
            .with_reason(crate::engine::UserReason::CaptureMiB(limit_mib)));
        }
        encode.map_err(|error| Error::new("png", error))?;
        Ok(writer.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(number: u32, x: i64, y: i64) -> Page {
        Page {
            number,
            bounds: [x, y, x + 620, y + 800],
            matrix: [1., 0., 0., -1., 0., 800.],
        }
    }

    #[test]
    fn clip_outer_margins_keep_interior_gaps_and_the_device_grid() {
        let pieces = [page(1, -60, -250), page(2, 580, 120)];
        let plan = Plan::freeze([30, 40, 1490, 360], pieces.into_iter())
            .unwrap()
            .unwrap();
        assert_eq!(plan.bounds, [30, 40, 1200, 360]);
        assert_eq!(plan.pieces, pieces);
        assert!(
            Plan::freeze([560, 50, 580, 300], pieces.into_iter())
                .unwrap()
                .is_none()
        );
        // 5K/6K HiDPI full-pane selections (>4096 px, <=8192 px) are accepted.
        let hidpi = Plan::freeze(
            [0, 0, 6016, 3384],
            [page(1, 0, 0), page(2, 5396, 2584)].into_iter(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(hidpi.bounds, [0, 0, 6016, 3384]);

        // Above 8192 px is still refused with CapturePixels(8192).
        let oversize = Plan::freeze(
            [0, 0, 8193, 100],
            [page(1, 0, 0), page(2, 8000, 0)].into_iter(),
        )
        .unwrap_err();
        assert_eq!(
            oversize.user_reason,
            Some(crate::engine::UserReason::CapturePixels(8192))
        );
    }

    #[test]
    fn high_entropy_png_above_16_mib_is_accepted_and_over_limit_is_refused() {
        // 2400 x 2400 pseudo-random RGBA produces a ~23 MiB PNG (>16 MiB, <=128 MiB).
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut raw = vec![0u8; 2400 * 2400 * 4];
        for chunk in raw.as_chunks_mut::<8>().0 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            chunk.copy_from_slice(&state.to_le_bytes());
        }
        let image = RgbaImage::from_raw(2400, 2400, raw).unwrap();
        let png = Captured {
            image: image.clone(),
        }
        .into_png()
        .unwrap();
        assert!(
            png.len() > (16 << 20),
            "synthetic capture should exceed old 16 MiB PNG limit (got {} bytes)",
            png.len()
        );
        let refused = Captured { image }
            .into_png_with_limit(16 << 20)
            .unwrap_err();
        assert_eq!(
            refused.user_reason,
            Some(crate::engine::UserReason::CaptureMiB(16))
        );
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn clipped_pieces_match_the_full_render_and_leave_gaps_transparent() {
        let temp = tempfile::tempdir().unwrap();
        let source = super::super::tests::fixture_source(
            &temp.path().canonicalize().unwrap(),
            "release/packaged-core-smoke.pdf",
        );
        let render = |selection, pages: &[Page]| {
            let plan = Plan::freeze(selection, pages.iter().copied())
                .unwrap()
                .unwrap();
            let capture = plan.render(&source, 512, &Stop::default()).unwrap();
            let png = capture.into_png().unwrap();
            image::load_from_memory(&png).unwrap().into_rgba8()
        };
        let pieces = [page(1, 0, 0), page(2, 641, 70)];
        let full = render([0, 0, 1261, 870], &pieces);
        let crop = render([50, 45, 906, 785], &pieces);
        assert_eq!(crop.dimensions(), (856, 740));
        assert_eq!(crop.get_pixel(580, 125)[3], 0);
        assert_eq!(crop.get_pixel(800, 4)[3], 0);
        assert_eq!(crop.get_pixel(800, 125)[3], 255);
        assert!(crop.pixels().any(|p| p[3] == 255 && p[0] < 80));
        let expected = image::imageops::crop_imm(&full, 50, 45, 856, 740).to_image();
        assert_eq!(
            expected
                .pixels()
                .zip(crop.pixels())
                .filter(|(a, b)| a != b)
                .count(),
            0
        );
        let stop = Stop::default();
        stop.stop();
        let plan = Plan::freeze([0, 0, 100, 100], pieces.into_iter())
            .unwrap()
            .unwrap();
        assert!(plan.render(&source, 512, &stop).is_err());
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn a_page_with_a_cut_picture_is_not_captured() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let area = Page {
            number: 1,
            bounds: [0, 0, 100, 100],
            matrix: [1., 0., 0., -1., 0., 100.],
        };
        for rows in [100, 90] {
            let samples = "7f".repeat(100 * rows);
            let objects = [
                "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
                "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_owned(),
                "<</Type/Page/Parent 2 0 R/MediaBox[0 0 100 100]/Contents 4 0 R\
                 /Resources<</XObject<</I 5 0 R>>>>>>"
                    .to_owned(),
                "<</Length 24>>stream\n100 0 0 100 0 0 cm /I Do\nendstream".to_owned(),
                format!(
                    "<</Type/XObject/Subtype/Image/Width 100/Height 100/BitsPerComponent 8\
                     /ColorSpace/DeviceGray/Filter/ASCIIHexDecode/Length {}>>stream\n{samples}\nendstream",
                    samples.len()
                ),
            ];
            let mut pdf = "%PDF-1.7\n".to_owned();
            let mut table = "xref\n0 6\n0000000000 65535 f \n".to_owned();
            for (index, object) in objects.iter().enumerate() {
                table += &format!("{:010} 00000 n \n", pdf.len());
                pdf += &format!("{} 0 obj\n{object}\nendobj\n", index + 1);
            }
            let start = pdf.len();
            pdf += &format!("{table}trailer<</Size 6/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n");
            let path = root.join(format!("scan-{rows}.pdf"));
            std::fs::write(&path, pdf).unwrap();
            let source = super::super::tests::local_source(&root, path);
            let plan = Plan::freeze([0, 0, 100, 100], std::iter::once(area))
                .unwrap()
                .unwrap();
            let code = plan
                .render(&source, 512, &Stop::default())
                .err()
                .map(|error| error.code);
            let refused = (rows < 100).then(|| "damaged-image".to_owned());
            assert_eq!(code.map(|code| code.to_string()), refused);
        }
    }
}
