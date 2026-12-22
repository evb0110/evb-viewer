//! A 140 MP bitonal page: above the earlier 64 MP decode and render limits.
use djvu_rs::Bitmap;
use evb_djvu::{convert, render, Document, RenderOptions};

const WIDTH: u16 = 10_000;
const HEIGHT: u16 = 14_000;

fn page(sjbz: &[u8]) -> Vec<u8> {
    let mut info = [WIDTH.to_be_bytes(), HEIGHT.to_be_bytes()].concat();
    info.extend_from_slice(&[26, 0, 88, 2, 22, 1]); // version, 600 DPI, gamma
    let mut form = b"DJVUINFO".to_vec();
    form.extend_from_slice(&(info.len() as u32).to_be_bytes());
    form.extend_from_slice(&info);
    form.extend_from_slice(b"Sjbz");
    form.extend_from_slice(&(sjbz.len() as u32).to_be_bytes());
    form.extend_from_slice(sjbz);
    let mut file = b"AT&TFORM".to_vec();
    file.extend_from_slice(&(form.len() as u32).to_be_bytes());
    file.extend_from_slice(&form);
    file
}

fn marked(width: u32, height: u32) -> Vec<u8> {
    let mut bitmap = Bitmap::new(width, height);
    for y in height - 100..height {
        for x in width - 100..width {
            bitmap.set(x, y, true);
        }
    }
    djvu_rs::jb2::encode::encode_jb2(&bitmap)
}

#[test]
fn a_140_megapixel_page_renders_and_converts() {
    let input = page(&marked(WIDTH.into(), HEIGHT.into()));
    let mut document = Document::open(&input).unwrap();
    let raster = render(
        document.page(1, |_| unreachable!()).unwrap(),
        &RenderOptions::default(),
    )
    .unwrap()
    .unwrap();
    assert_eq!((raster.width, raster.height), (10_000, 14_000));
    assert_eq!(raster.bytes[..3], [255; 3]);
    assert_eq!(raster.bytes[raster.bytes.len() - 3..], [0; 3]);
    drop(raster);
    let result = convert(&input, &Default::default(), |_, _| true).unwrap();
    assert_eq!(result.page_count, 1);
}

#[test]
fn a_page_header_the_data_cannot_back_still_fails() {
    let stream = marked(WIDTH.into(), HEIGHT.into());
    // Truncated data behind a large header, and a header above the limit.
    for sjbz in [stream[..8].to_vec(), marked(13_000, 13_000)] {
        let input = page(&sjbz);
        let mut document = Document::open(&input).unwrap();
        let page = document.page(1, |_| unreachable!()).unwrap();
        assert!(render(page, &RenderOptions::default()).is_err());
    }
}
