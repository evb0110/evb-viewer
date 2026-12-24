use super::*;
use std::io::Cursor;

mod external_tool {
    include!("../../../test-support/external_tool.rs");
}

fn stream_page(width: u32, height: u32, pixels: &[u8]) -> (StreamedTiffPage, Cursor<Vec<u8>>) {
    // One continuous zlib stream, admitted as multiple rows rather than one
    // independently encoded image per source chunk.
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    for row in pixels.chunks_exact(width as usize) {
        encoder.write_all(row).unwrap();
    }
    let data = encoder.finish().unwrap();
    let region = StreamData {
        offset: 0,
        len: data.len() as u64,
    };
    (
        StreamedTiffPage {
            width,
            height,
            dpi_x: 72.0,
            dpi_y: 144.0,
            orientation: 1,
            color_space: TiffColorSpace::Gray,
            icc_profile: None,
            bits_per_component: 8,
            codec: TiffStreamCodec::Flate {
                predictor: false,
                invert: false,
            },
            data: region,
            alpha: None,
        },
        Cursor::new(data),
    )
}

fn output(
    page: &StreamedTiffPage,
    source: &mut Cursor<Vec<u8>>,
    width_points: Option<f64>,
) -> Vec<u8> {
    let mut writer = PdfWriter::new_deferred(Vec::new(), None, width_points).unwrap();
    writer
        .add_streamed_tiff_page(page, source, None, None, 0, || Ok(()))
        .unwrap();
    writer.finish().unwrap()
}

fn reference_pixels(
    width: u32,
    height: u32,
    pixels: &[u8],
    orientation: u16,
) -> (u32, u32, Vec<u8>) {
    let (w, h) = if orientation >= 5 {
        (height, width)
    } else {
        (width, height)
    };
    let mut result = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let (sx, sy) = match orientation {
                1 => (x, y),
                2 => (width - 1 - x, y),
                3 => (width - 1 - x, height - 1 - y),
                4 => (x, height - 1 - y),
                5 => (y, x),
                6 => (y, height - 1 - x),
                7 => (width - 1 - y, height - 1 - x),
                8 => (width - 1 - y, x),
                _ => unreachable!(),
            };
            result.push(pixels[(sy * width + sx) as usize]);
        }
    }
    (w, h, result)
}

#[test]
fn streamed_tiff_one_painted_image_all_orientations_match_single_image_reference() {
    use std::{
        fs,
        process::Command,
        time::{SystemTime, UNIX_EPOCH},
    };
    let tool = external_tool::tool_path("PDFTOPPM_PATH", "poppler", "pdftoppm");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "evb-tiff-stream-render-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir(&dir).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());
    let (w, h) = (13, 7);
    let pixels: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).map(move |x| ((x * 37 + y * 31 + y * y * 13 + x * y * 3) % 256) as u8))
        .collect();
    for orientation in 1..=8 {
        use tiff::{
            decoder::Decoder,
            encoder::{colortype::Gray8, Rational, TiffEncoder},
            tags::{ResolutionUnit, Tag},
        };
        let mut input = Cursor::new(Vec::new());
        {
            let mut encoder = TiffEncoder::new(&mut input).unwrap();
            let mut image = encoder.new_image::<Gray8>(w, h).unwrap();
            image.rows_per_strip(3).unwrap();
            image.resolution_unit(ResolutionUnit::Inch);
            image.x_resolution(Rational { n: 72, d: 1 });
            image.y_resolution(Rational { n: 144, d: 1 });
            image
                .encoder()
                .write_tag(Tag::Orientation, orientation)
                .unwrap();
            image.write_data(&pixels).unwrap();
        }
        let mut decoder = Decoder::new(Cursor::new(input.into_inner())).unwrap();
        let mut source = Cursor::new(Vec::new());
        let page = crate::tiff_io::decode_streamed_tiff_frame(
            &mut decoder,
            &mut source,
            None,
            8 * 1024 * 1024,
            || Ok(()),
        )
        .unwrap();
        let (rw, rh, expected) = reference_pixels(w, h, &pixels, orientation);
        let (dx, dy) = if orientation >= 5 {
            (144, 72)
        } else {
            (72, 144)
        };
        assert_eq!((page.width, page.height, page.orientation), (rw, rh, 1));
        assert_eq!((page.dpi_x, page.dpi_y), (f64::from(dx), f64::from(dy)));
        let reference = ImagePage {
            width: rw,
            height: rh,
            dpi_x: dx,
            dpi_y: dy,
            color_space: "DeviceGray",
            icc_profile: None,
            payload: ImagePayload::RawFlate {
                data: deflate_bytes(&expected).unwrap(),
                decode_params: "<< /Predictor 1 >>".into(),
            },
        };
        for target in [None, Some(26.0)] {
            let candidate = output(&page, &mut source, target);
            let text = String::from_utf8_lossy(&candidate);
            let nw = f64::from(rw) * 72.0 / f64::from(dx);
            let nh = f64::from(rh) * 72.0 / f64::from(dy);
            let pw = target.unwrap_or(nw);
            let ph = nh * (pw / nw);
            assert!(text.contains(&format!("/MediaBox [0 0 {pw:.4} {ph:.4}]")));
            assert_eq!(text.matches("/Subtype /Image").count(), 1);
            assert!(text.contains("/Resources << /XObject << /Im1 4 0 R >> >>"));
            let mut writer = PdfWriter::new_deferred(Vec::new(), None, target).unwrap();
            writer.add_image_page(&reference, None, None, 0).unwrap();
            let reference_pdf = writer.finish().unwrap();
            let render = |name: &str, pdf: &[u8]| {
                let path = dir.join(format!("{name}.pdf"));
                let prefix = dir.join(name);
                fs::write(&path, pdf).unwrap();
                let result = Command::new(&tool)
                    .args(["-r", "144", "-gray", "-singlefile"])
                    .arg(path)
                    .arg(&prefix)
                    .output()
                    .unwrap();
                assert!(
                    result.status.success(),
                    "{}",
                    String::from_utf8_lossy(&result.stderr)
                );
                fs::read(prefix.with_extension("pgm")).unwrap()
            };
            assert_eq!(
                render("stream", &candidate),
                render("reference", &reference_pdf),
                "orientation {orientation}, target {target:?}"
            );
        }
    }
}

#[test]
fn streamed_tiff_truncated_spill_refused_before_first_pdf_object() {
    let (page, mut source) = stream_page(3, 2, &[0; 6]);
    source.get_mut().pop();
    let mut writer = PdfWriter::new_deferred(Vec::new(), None, None).unwrap();
    assert!(writer
        .add_streamed_tiff_page(&page, &mut source, None, None, 0, || Ok(()))
        .is_err());
    assert!(writer.inner.is_empty());
}

#[test]
fn streamed_tiff_16bit_after_pdf14_header_requests_pdf15() {
    let (mut page, _) = stream_page(2, 1, &[0, 0]);
    let data = deflate_bytes(&[0x12, 0x34, 0xab, 0xcd]).unwrap();
    page.bits_per_component = 16;
    page.data = StreamData {
        offset: 0,
        len: data.len() as u64,
    };
    let mut writer = PdfWriter::new(Vec::new(), None).unwrap();
    writer
        .add_streamed_tiff_page(&page, &mut Cursor::new(data), None, None, 0, || Ok(()))
        .unwrap();
    let pdf = writer.finish().unwrap();
    let text = String::from_utf8_lossy(&pdf);
    assert!(text.contains("/BitsPerComponent 16"));
    assert!(text.contains("/Version /1.5"));
}

#[test]
fn streamed_tiff_cancels_during_bounded_spill_copy() {
    let (mut page, _) = stream_page(256, 256, &vec![0; 256 * 256]);
    // The writer receives a validated stream from its decoder. Use a large
    // exact-length region to exercise its copy loop without a codec claim.
    let data = vec![0; 96 * 1024];
    page.data = StreamData {
        offset: 0,
        len: data.len() as u64,
    };
    let mut writer = PdfWriter::new_deferred(Vec::new(), None, None).unwrap();
    let mut calls = 0;
    let result =
        writer.add_streamed_tiff_page(&page, &mut Cursor::new(data), None, None, 0, || {
            calls += 1;
            if calls >= 3 {
                Err("cancelled".into())
            } else {
                Ok(())
            }
        });
    assert!(result.is_err());
    assert!(writer.bytes_written < 96 * 1024);
}

#[cfg(unix)]
#[test]
fn streamed_tiff_after_four_and_ten_gib_uses_valid_xref() {
    use std::{
        fs::{self, File},
        io::{Read, Seek, SeekFrom},
        process::Command,
        time::{SystemTime, UNIX_EPOCH},
    };
    struct Sparse(File);
    impl IoWrite for Sparse {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.write(b)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.0.flush()
        }
    }
    impl SparseZeroFillWrite for Sparse {
        fn write_zero_gap(&mut self, len: u64) -> std::io::Result<()> {
            self.0
                .seek(SeekFrom::Current(i64::try_from(len).unwrap()))?;
            Ok(())
        }
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "evb-tiff-stream-offset-{}-{nonce}.pdf",
        std::process::id()
    ));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(path.clone());
    let qpdf = external_tool::tool_path("QPDF_PATH", "qpdf", "qpdf");
    for (bytes, wide) in [(4u64 << 30, false), (10u64 << 30, true)] {
        let mut writer = PdfWriter::new(Sparse(File::create(&path).unwrap()), None).unwrap();
        writer.add_sparse_filler_stream(bytes).unwrap();
        let (page, mut source) = stream_page(3, 2, &[0, 50, 100, 150, 200, 250]);
        writer
            .add_streamed_tiff_page(&page, &mut source, None, None, 0, || Ok(()))
            .unwrap();
        let (sink, count) = writer.finish_with_bytes_written().unwrap();
        drop(sink);
        assert_eq!(fs::metadata(&path).unwrap().len(), count);
        let mut file = File::open(&path).unwrap();
        file.seek(SeekFrom::End(-2048)).unwrap();
        let mut tail = Vec::new();
        file.read_to_end(&mut tail).unwrap();
        assert_eq!(String::from_utf8_lossy(&tail).contains("/Type /XRef"), wide);
        let check = Command::new(&qpdf)
            .arg("--check")
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stderr)
        );
    }
}

#[test]
fn streamed_tiff_rejects_not_physically_normalized_before_writing() {
    let (mut page, mut source) = stream_page(3, 2, &[1, 2, 3, 4, 5, 6]);
    page.orientation = 2;
    let mut writer = PdfWriter::new_deferred(Vec::new(), None, None).unwrap();
    assert!(writer
        .add_streamed_tiff_page(&page, &mut source, None, None, 0, || Ok(()))
        .is_err());
    assert!(writer.inner.is_empty());
}

#[test]
fn streamed_tiff_alpha_has_one_painted_image_and_preserves_visible_gray() {
    use std::{
        fs,
        process::Command,
        time::{SystemTime, UNIX_EPOCH},
    };
    let tool = external_tool::tool_path("PDFTOPPM_PATH", "poppler", "pdftoppm");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("evb-tiff-alpha-{}-{nonce}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());
    let (w, h) = (64u32, 16u32);
    let render = |associated: bool| {
        let alpha: Vec<u8> = (0..w * h)
            .map(|i| [0, 85, 170, 255][((i % w) / 16) as usize])
            .collect();
        let color: Vec<u8> = alpha
            .iter()
            .map(|a| {
                if associated {
                    (u16::from(*a) * 153 / 255) as u8
                } else {
                    153
                }
            })
            .collect();
        let (mut page, _) = stream_page(w, h, &color);
        page.dpi_y = 72.0;
        let mut bytes = deflate_bytes(&color).unwrap();
        let opacity = deflate_bytes(&alpha).unwrap();
        page.data = StreamData {
            offset: 0,
            len: bytes.len() as u64,
        };
        page.alpha = Some(TiffAlpha {
            data: StreamData {
                offset: bytes.len() as u64,
                len: opacity.len() as u64,
            },
            bits_per_component: 8,
            predictor: false,
            associated,
        });
        bytes.extend(opacity);
        let pdf = output(&page, &mut Cursor::new(bytes), None);
        let text = String::from_utf8_lossy(&pdf);
        assert_eq!(text.matches("/Subtype /Image").count(), 2);
        assert!(text.contains("/Resources << /XObject << /Im1 4 0 R >> >>"));
        assert!(text.contains("/SMask 6 0 R"));
        assert_eq!(text.matches("/Im1 Do Q").count(), 1);
        assert_eq!(text.contains("/Matte [0]"), associated);
        let path = dir.join("page.pdf");
        let prefix = dir.join("page");
        fs::write(&path, pdf).unwrap();
        let result = Command::new(&tool)
            .args(["-r", "288", "-gray", "-singlefile"])
            .arg(path)
            .arg(&prefix)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        fs::read(prefix.with_extension("pgm")).unwrap()
    };
    let straight = render(false);
    let associated = render(true);
    // Four display pixels per source pixel eliminate renderer edge filtering.
    // Compare each output independently, rather than merely against the other.
    let a = crate::netpbm::parse_netpbm(&straight, u64::from(w * h) * 16).unwrap();
    let b = crate::netpbm::parse_netpbm(&associated, u64::from(w * h) * 16).unwrap();
    assert_eq!((a.width, a.height), (w * 4, h * 4));
    assert_eq!((b.width, b.height), (w * 4, h * 4));
    let expected: Vec<_> = (0..w * h * 16)
        .map(|i| [255u8, 221, 187, 153][((i % (w * 4)) / 64) as usize])
        .collect();
    assert_eq!(a.pixels, expected);
    assert_eq!(b.pixels, expected);
}
