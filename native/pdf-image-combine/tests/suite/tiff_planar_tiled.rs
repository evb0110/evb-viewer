use std::io::Cursor;

use evb_pdf_image_combine::{
    write_pdf, FramePolicy, ImageCompression, ImageProcessing, ImageSpec, InputSource,
    PdfBuildOptions, PdfPageSpec,
};
use tiff::{encoder::TiffEncoder, tags::Tag};

fn encode_planar_tiled_rgba_tiff(width: u32, height: u32, tile_size: u32) -> Vec<u8> {
    let tiles_across = width.div_ceil(tile_size);
    let tiles_down = height.div_ceil(tile_size);
    let tiles_per_plane = (tiles_across * tiles_down) as usize;
    let tile_bytes = (tile_size as usize) * (tile_size as usize);
    let plane_values = [200u8, 10u8, 20u8, 255u8];

    let mut bytes = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut bytes).unwrap();
    let mut dir = encoder.image_directory().unwrap();
    let mut offsets = Vec::with_capacity(tiles_per_plane * 4);
    let mut counts = Vec::with_capacity(tiles_per_plane * 4);
    for value in plane_values {
        let tile = vec![value; tile_bytes];
        for _ in 0..tiles_per_plane {
            offsets.push(u32::try_from(dir.write_data(&tile[..]).unwrap()).unwrap());
            counts.push(u32::try_from(tile.len()).unwrap());
        }
    }
    dir.write_tag(Tag::ImageWidth, width).unwrap();
    dir.write_tag(Tag::ImageLength, height).unwrap();
    dir.write_tag(Tag::BitsPerSample, &[8u16, 8, 8, 8][..])
        .unwrap();
    dir.write_tag(Tag::Compression, 1u16).unwrap();
    dir.write_tag(Tag::PhotometricInterpretation, 2u16).unwrap();
    dir.write_tag(Tag::SamplesPerPixel, 4u16).unwrap();
    dir.write_tag(Tag::PlanarConfiguration, 2u16).unwrap();
    dir.write_tag(Tag::TileWidth, tile_size).unwrap();
    dir.write_tag(Tag::TileLength, tile_size).unwrap();
    dir.write_tag(Tag::TileOffsets, &offsets[..]).unwrap();
    dir.write_tag(Tag::TileByteCounts, &counts[..]).unwrap();
    dir.write_tag(Tag::ExtraSamples, &[2u16][..]).unwrap();
    dir.finish().unwrap();
    bytes.into_inner()
}

fn combine_single_tiff(file_name: &str, data: &[u8]) -> evb_pdf_image_combine::Result<Vec<u8>> {
    let spec = PdfPageSpec::Image {
        page_size: None,
        placement: None,
        rotation_degrees: 0,
        image: ImageSpec {
            source: InputSource::Bytes { file_name, data },
            compression: ImageCompression::Auto,
            processing: ImageProcessing::None,
            size_guardrail: None,
        },
        frames: FramePolicy::All,
    };
    write_pdf(Vec::new(), [spec], &PdfBuildOptions::default(), |_| {})
}

#[test]
fn rejects_planar_tiled_tiff_with_partial_bottom_tile_and_combines_aligned_control() {
    let partial = encode_planar_tiled_rgba_tiff(16, 17, 16);
    let error = combine_single_tiff("partial-bottom.tif", &partial)
        .expect_err("partial bottom-tile planar tiled TIFF must fail cleanly instead of panicking");
    assert!(
        error.to_string().contains("partial bottom tiles"),
        "unexpected error: {error}"
    );

    let aligned = encode_planar_tiled_rgba_tiff(16, 16, 16);
    let pdf = combine_single_tiff("aligned.tif", &aligned).unwrap();
    assert!(pdf.starts_with(b"%PDF-1.4\n"));
    let pdf_text = String::from_utf8_lossy(&pdf);
    assert!(pdf_text.contains("/Width 16"));
    assert!(pdf_text.contains("/Height 16"));
    assert!(pdf_text.contains("/ColorSpace /DeviceRGB"));
}
