use evb_native_support::job::Host;
use evb_pdf_image_combine::job::write_images;
use std::io::{self, Write};

struct Images<'a> {
    data: &'a [u8],
    workers: usize,
}

impl Host for Images<'_> {
    fn input_len(&self, _: usize) -> io::Result<u64> {
        Ok(self.data.len() as u64)
    }
    fn read_at(&self, _: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        buffer.copy_from_slice(&self.data[offset as usize..][..buffer.len()]);
        Ok(())
    }
    fn create(&self, _: &str) -> io::Result<Box<dyn Write + '_>> {
        unreachable!()
    }
    fn scratch(&self, _: &str) -> io::Result<Option<Vec<u8>>> {
        unreachable!()
    }
    fn rename(&self, _: &str, _: &str) -> io::Result<()> {
        unreachable!()
    }
    fn remove(&self, _: &str) -> io::Result<()> {
        unreachable!()
    }
    fn progress(&self, _: u32, _: u32) -> io::Result<()> {
        Ok(())
    }
    fn workers(&self) -> usize {
        self.workers
    }
}

fn combined(name: &str, data: &[u8], workers: usize) -> Vec<u8> {
    let mut pdf = Vec::new();
    let names = vec![name.to_owned(); workers];
    let pages = write_images(
        &Images { data, workers },
        &mut pdf,
        &names,
        0,
        workers,
        None,
    )
    .unwrap();
    assert_eq!(pages, workers);
    pdf
}

fn jpeg_exif(exif_unit: u16, denominator: u32) -> Vec<u8> {
    let mut tiff = b"MM\0*\0\0\0\x08\0\x03".to_vec();
    for (tag, offset) in [(0x11au16, 50u32), (0x11b, 58)] {
        tiff.extend(tag.to_be_bytes());
        tiff.extend([0, 5, 0, 0, 0, 1]);
        tiff.extend(offset.to_be_bytes());
    }
    tiff.extend([1, 0x28, 0, 3, 0, 0, 0, 1]);
    tiff.extend(exif_unit.to_be_bytes());
    tiff.extend([0; 6]);
    for num in [300u32, 150] {
        tiff.extend(num.to_be_bytes());
        tiff.extend(denominator.to_be_bytes());
    }
    tiff
}

fn jpeg(tiff: &[u8], jfif: Option<u16>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut out, 90);
    if let Some(dpi) = jfif {
        encoder.set_density(jpeg_encoder::PixelDensity::dpi(dpi));
    }
    encoder.add_exif_metadata(tiff).unwrap();
    encoder
        .encode(&[64; 600], 30, 20, jpeg_encoder::ColorType::Luma)
        .unwrap();
    out
}

#[test]
fn jpeg_uses_physical_exif_resolution_only_when_jfif_has_none() {
    for (unit, jfif, denom, expected) in [
        (2, None, 1, "7.2000 9.6000"),
        (3, None, 2, "5.6693 7.5393"),
        (2, Some(144), 1, "15.0000 10.0000"),
        (1, None, 1, "30.0000 20.0000"),
        (2, None, 0, "30.0000 20.0000"),
    ] {
        let pdf = combined("page.jpg", &jpeg(&jpeg_exif(unit, denom), jfif), 1);
        let page = String::from_utf8_lossy(&pdf)
            .lines()
            .find(|s| s.contains("/MediaBox"))
            .unwrap()
            .to_owned();
        assert!(
            page.contains(&format!("/MediaBox [0 0 {expected}]")),
            "{page}"
        );
    }
}

#[test]
fn jpeg_rejects_resolution_pointers_to_header_directory_or_truncated_values() {
    let good = jpeg_exif(2, 1);
    let mut cases = Vec::new();
    for offset in [0u32, 8, 44, 62, u32::MAX] {
        let mut exif = good.clone();
        exif[18..22].copy_from_slice(&offset.to_be_bytes());
        cases.push(exif);
    }
    let mut long = good.clone();
    long[12..14].copy_from_slice(&4u16.to_be_bytes());
    cases.push(long);
    let mut multi = good.clone();
    multi[14..18].copy_from_slice(&2u32.to_be_bytes());
    cases.push(multi);
    cases.push(good[..47].to_vec());
    // A complete IFD must include the next-directory pointer.
    let mut incomplete = good.clone();
    incomplete[8..10].copy_from_slice(&5u16.to_be_bytes());
    cases.push(incomplete);
    for exif in cases {
        for (jfif, expected) in [(None, "30.0000 20.0000"), (Some(144), "15.0000 10.0000")] {
            let pdf = combined("page.jpg", &jpeg(&exif, jfif), 1);
            let text = String::from_utf8_lossy(&pdf);
            assert!(
                text.contains(&format!("/MediaBox [0 0 {expected}]")),
                "{exif:?}"
            );
        }
    }
}

#[path = "metadata/orientation.rs"]
mod orientation;

#[path = "metadata/tiff_profile.rs"]
mod tiff_profile;
