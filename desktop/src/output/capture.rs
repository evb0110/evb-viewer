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

// packages/contracts/imageExportPlatformFeature.ts
/// A larger region is copied with fewer pixels.
const MAX_EDGE: i64 = 4096;
const MAX_PNG: usize = 16 << 20;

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
        let edge = (bounds[2] - bounds[0]).max(bounds[3] - bounds[1]);
        if edge > MAX_EDGE {
            let scale = MAX_EDGE as f64 / edge as f64;
            let fit = |edges: [i64; 4]| edges.map(|edge| (edge as f64 * scale).round() as i64);
            bounds = fit(bounds);
            for page in &mut pieces {
                page.bounds = fit(page.bounds);
                page.matrix = page.matrix.map(|value| value * scale);
            }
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
                let patience = Instant::now() + Duration::from_secs(10);
                let tile = loop {
                    generation += 1;
                    session.render(TileRequest {
                        generation,
                        page: piece.number,
                        matrix,
                        width,
                        height,
                        exact_placement: false,
                        exact_scans: false,
                        preview: false,
                        view: None,
                        coming: None,
                        opaque: true,
                        slice: serde_json::json!({"intent":"display"}),
                    })?;
                    match receive(&mut session, stop, deadline)? {
                        // The installed fonts are not listed yet.
                        Reply::Tile(tile) if tile.fonts.is_some() && Instant::now() < patience => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Reply::Tile(tile) => break tile,
                        Reply::PartialTile(_) => {
                            return Err(Error::new(
                                "damaged-image",
                                "A picture on the page misses rows",
                            ));
                        }
                        _ => return Err(Error::new("protocol", "Expected a page region")),
                    }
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
        Captured::encode(image)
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

pub struct Captured {
    pub png: Vec<u8>,
    #[cfg(not(target_os = "macos"))]
    pub image: RgbaImage,
}

impl Captured {
    fn encode(mut image: RgbaImage) -> Result<Self, Error> {
        let png = loop {
            let mut png = Vec::new();
            PngEncoder::new(&mut png)
                .write_image(
                    &image,
                    image.width(),
                    image.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|error| Error::new("png", error))?;
            if png.len() <= MAX_PNG {
                break png;
            }
            let scale = (MAX_PNG as f64 / png.len() as f64).sqrt() * 0.95;
            let [w, h] = [image.width(), image.height()]
                .map(|side| ((f64::from(side) * scale) as u32).max(1));
            image = image::imageops::thumbnail(&image, w, h);
        };
        Ok(Self {
            png,
            #[cfg(not(target_os = "macos"))]
            image,
        })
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
        // Two pages 5000 pixels across: 4096 pixels of the same pages.
        let wide = Plan::freeze(
            [0, 0, 5000, 100],
            [page(1, 0, 0), page(2, 4380, 0)].into_iter(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(wide.bounds, [0, 0, 4096, 82]);
        assert_eq!(wide.pieces[1].bounds, [3588, 0, 4096, 655]);
        assert_eq!(wide.pieces[1].matrix[5], 800. * 0.8192);
    }

    #[test]
    fn a_region_whose_png_is_too_large_is_copied_smaller() {
        let mut seed = 1_u32;
        let noise = RgbaImage::from_fn(2100, 2100, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            image::Rgba(seed.to_be_bytes())
        });
        let copied = Captured::encode(noise).unwrap();
        assert!(copied.png.len() <= MAX_PNG);
        let image = image::load_from_memory(&copied.png).unwrap();
        assert_eq!(image.width(), image.height());
        assert!((1500..2100).contains(&image.width()));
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
            image::load_from_memory(&capture.png).unwrap().into_rgba8()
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
