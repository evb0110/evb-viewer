use std::io::Cursor;
use tiff::{
    encoder::{colortype, TiffEncoder},
    tags::Tag,
};

#[test]
fn tiff_profiles_are_per_frame_match_samples_and_keep_neutral_rgb() {
    let gray = include_bytes!("../fixtures/gray-gamma18.icc");
    let rgb = include_bytes!("../../../hayro-jpeg2000/assets/ProPhoto-v2-micro.icc");
    let mut tiff = Cursor::new(Vec::new());
    let mut writer = TiffEncoder::new(&mut tiff).unwrap();
    let mut first = writer.new_image::<colortype::Gray8>(3, 2).unwrap();
    first
        .encoder()
        .write_tag(Tag::IccProfile, gray.as_slice())
        .unwrap();
    first.write_data(&[32, 64, 96, 128, 160, 192]).unwrap();
    for profile in [Some(rgb.as_slice()), Some(gray.as_slice()), None] {
        let mut image = writer.new_image::<colortype::RGBA8>(3, 2).unwrap();
        if let Some(profile) = profile {
            image.encoder().write_tag(Tag::IccProfile, profile).unwrap();
        }
        image.write_data(&[128; 24]).unwrap();
    }
    let data = tiff.into_inner();
    // The host API counts inputs and TIFF frames independently.
    let mut pdf = Vec::new();
    let count = evb_pdf_image_combine::job::write_images(
        &super::Images {
            data: &data,
            workers: 1,
        },
        &mut pdf,
        &["pages.tiff".into()],
        0,
        1,
        None,
    )
    .unwrap();
    assert_eq!(count, 4);
    let text = String::from_utf8_lossy(&pdf);
    assert_eq!(text.matches("/ICCBased").count(), 2);
    assert_eq!(text.matches("/N 1 /Alternate /DeviceGray").count(), 1);
    assert_eq!(text.matches("/N 3 /Alternate /DeviceRGB").count(), 1);
    assert_eq!(text.matches("/ColorSpace /DeviceGray").count(), 2);
    for profile in [gray.as_slice(), rgb.as_slice()] {
        assert!(pdf.windows(profile.len()).any(|s| s == profile));
    }
}

#[test]
fn bilevel_tiff_gray_profile_is_used_by_the_one_bit_image() {
    let gray = include_bytes!("../fixtures/gray-gamma18.icc");
    let mut bytes = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut bytes).unwrap();
    let mut dir = encoder.image_directory().unwrap();
    let offset = u32::try_from(dir.write_data(&[0xa5u8, 0x81][..]).unwrap()).unwrap();
    dir.write_tag(Tag::ImageWidth, 8u32).unwrap();
    dir.write_tag(Tag::ImageLength, 2u32).unwrap();
    dir.write_tag(Tag::BitsPerSample, 1u16).unwrap();
    dir.write_tag(Tag::Compression, 1u16).unwrap();
    dir.write_tag(Tag::PhotometricInterpretation, 0u16).unwrap();
    dir.write_tag(Tag::SamplesPerPixel, 1u16).unwrap();
    dir.write_tag(Tag::RowsPerStrip, 2u32).unwrap();
    dir.write_tag(Tag::StripOffsets, offset).unwrap();
    dir.write_tag(Tag::StripByteCounts, 2u32).unwrap();
    dir.write_tag(Tag::IccProfile, gray.as_slice()).unwrap();
    dir.finish().unwrap();
    let pdf = super::combined("bits.tiff", bytes.get_ref(), 1);
    let text = String::from_utf8_lossy(&pdf);
    let image = text
        .lines()
        .find(|line| line.contains("/Subtype /Image"))
        .unwrap();
    assert!(image.contains("/ColorSpace [/ICCBased "));
    assert!(image.contains("/BitsPerComponent 1"));
    assert!(text.contains("/N 1 /Alternate /DeviceGray"));
    assert!(pdf.windows(gray.len()).any(|s| s == gray.as_slice()));
}

fn rgb_tiff(profile: Option<&[u8]>) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut bytes).unwrap();
    let mut image = encoder.new_image::<colortype::RGB8>(3, 2).unwrap();
    if let Some(profile) = profile {
        image.encoder().write_tag(Tag::IccProfile, profile).unwrap();
    }
    image.write_data(&[100, 40, 200].repeat(6)).unwrap();
    bytes.into_inner()
}

#[test]
fn tiff_ignores_incomplete_icc_header_and_truncated_tag_body() {
    let rgb = include_bytes!("../../../hayro-jpeg2000/assets/ProPhoto-v2-micro.icc");
    let plain = rgb_tiff(None);
    let short_profile = rgb_tiff(Some(&rgb[..rgb.len() - 1]));
    let mut truncated_tag = rgb_tiff(Some(rgb.as_slice()));
    // Keep image data and IFD intact, but move only the ICC value offset to EOF.
    let little = &truncated_tag[..2] == b"II";
    let u16_at = |data: &[u8]| {
        let bytes = data.try_into().unwrap();
        if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        }
    };
    let u32_at = |data: &[u8]| {
        let bytes = data.try_into().unwrap();
        if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    };
    let ifd = u32_at(&truncated_tag[4..8]) as usize;
    let count = usize::from(u16_at(&truncated_tag[ifd..ifd + 2]));
    let entry = (0..count)
        .map(|index| ifd + 2 + index * 12)
        .find(|offset| u16_at(&truncated_tag[*offset..*offset + 2]) == 34675)
        .unwrap();
    let offset = u32::try_from(truncated_tag.len() - 1).unwrap();
    let value = if little {
        offset.to_le_bytes()
    } else {
        offset.to_be_bytes()
    };
    truncated_tag[entry + 8..entry + 12].copy_from_slice(&value);

    for workers in [1, 2] {
        let baseline = super::combined("page.tiff", &plain, workers);
        assert_eq!(
            super::combined("page.tiff", &short_profile, workers),
            baseline
        );
        assert_eq!(
            super::combined("page.tiff", &truncated_tag, workers),
            baseline
        );
    }
}

#[test]
fn tiff_ignores_profiles_with_out_of_bounds_tag_tables() {
    let rgb = include_bytes!("../../../hayro-jpeg2000/assets/ProPhoto-v2-micro.icc");
    let plain = rgb_tiff(None);
    let mut empty_table = rgb.to_vec();
    empty_table[128..132].copy_from_slice(&0u32.to_be_bytes());
    let mut bad_count = rgb.to_vec();
    bad_count[128..132].copy_from_slice(&u32::MAX.to_be_bytes());
    let mut bad_offset = rgb.to_vec();
    bad_offset[136..140].copy_from_slice(&(rgb.len() as u32 + 100).to_be_bytes());
    let mut in_table = rgb.to_vec();
    in_table[136..140].copy_from_slice(&132u32.to_be_bytes());
    let mut bad_size = rgb.to_vec();
    bad_size[140..144].copy_from_slice(&u32::MAX.to_be_bytes());
    let mut padding_only = rgb.to_vec();
    padding_only.extend([0; 128]);
    padding_only[136..140].copy_from_slice(&(rgb.len() as u32 + 4).to_be_bytes());
    for workers in [1, 2] {
        let baseline = super::combined("page.tiff", &plain, workers);
        for profile in [
            &empty_table,
            &bad_count,
            &bad_offset,
            &in_table,
            &bad_size,
            &padding_only,
        ] {
            let malformed = rgb_tiff(Some(profile));
            assert_eq!(super::combined("page.tiff", &malformed, workers), baseline);
        }
        // The bundled micro-profile shares data between tags. Such valid
        // shared ranges must be retained, rather than rejected as overlapping.
        let valid = super::combined("page.tiff", &rgb_tiff(Some(rgb)), workers);
        assert!(valid.windows(rgb.len()).any(|window| window == rgb));
    }
}
