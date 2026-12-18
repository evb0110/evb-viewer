use evb_pdf_image_combine::{
    write_pdf, FramePolicy, ImageCompression, ImageProcessing, ImageSpec, InputSource, PageSpec,
    PdfBuildOptions,
};
use std::path::Path;

#[test]
fn bitmapv5_embedded_icc_profile_is_written_as_iccbased_pdf_colorspace() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/browser/image-combine-w01/bmp-24-v5-adobe-rgb.bmp");
    let bmp_bytes = std::fs::read(&fixture).unwrap();
    let expected_icc = &bmp_bytes[14 + 1276..14 + 1276 + 472];
    assert_eq!(expected_icc.get(36..40), Some(b"acsp".as_slice()));

    let spec = PageSpec::Image {
        page_size: None,
        placement: None,
        rotation_degrees: 0,
        image: ImageSpec {
            source: InputSource::Bytes {
                file_name: "bmp-24-v5-adobe-rgb.bmp",
                data: &bmp_bytes,
            },
            compression: ImageCompression::Auto,
            processing: ImageProcessing::None,
            size_guardrail: None,
        },
        frames: FramePolicy::ExactlyOne,
    };

    let pdf_bytes = write_pdf(Vec::new(), vec![spec], &PdfBuildOptions::default(), |_| {})
        .expect("BMP combine should succeed");

    // Verify the PDF image XObject uses [/ICCBased ...] and embeds the exact 472-byte profile.
    assert!(
        pdf_bytes.windows(9).any(|w| w == b"/ICCBased"),
        "expected /ICCBased color space in generated PDF"
    );
    assert!(
        pdf_bytes
            .windows(expected_icc.len())
            .any(|w| w == expected_icc),
        "expected exact 472-byte embedded ICC profile stream in generated PDF"
    );
}
