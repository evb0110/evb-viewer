use super::combined;

#[test]
fn png_combines_exif_mirrors_and_rotations() {
    check_orientations("png");
}

#[test]
fn webp_combines_exif_mirrors_and_rotations() {
    check_orientations("webp");
}

fn check_orientations(format: &str) {
    let samples: Vec<u8> = (0..18).map(|n| 13 * n).collect();
    for orientation in 1u8..=8 {
        let mut exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
        exif.extend([orientation, 0, 0, 0, 0, 0, 0, 0]);
        let data = encode(format, &samples, Some(&exif));
        let degrees = [0, 0, 180, 180, 270, 90, 90, 270][usize::from(orientation - 1)];
        let mirrored = matches!(orientation, 2 | 4 | 5 | 7);
        let name = format!("page.{format}");
        for workers in [1, 2] {
            let bytes = combined(&name, &data, workers);
            let pdf = String::from_utf8_lossy(&bytes);
            assert_eq!(
                pdf.matches("q -3.0000 0 0 2.0000 3.0000 0 cm").count(),
                if mirrored { workers } else { 0 },
                "{name} orientation {orientation}"
            );
            if degrees > 0 {
                assert_eq!(
                    pdf.matches(&format!(" /Rotate {degrees} ")).count(),
                    workers,
                    "{name} orientation {orientation}"
                );
            } else {
                assert!(!pdf.contains("/Rotate "));
            }
        }
    }
}

fn encode(format: &str, samples: &[u8], exif: Option<&[u8]>) -> Vec<u8> {
    if format == "png" {
        let mut png = evb_raster_io::encode_png(evb_raster_io::PixelBuffer::Rgb {
            width: 3,
            height: 2,
            stride: 9,
            data: samples,
        })
        .unwrap();
        if let Some(exif) = exif {
            let mut chunk = (exif.len() as u32).to_be_bytes().to_vec();
            chunk.extend(b"eXIf");
            chunk.extend(exif);
            chunk.extend(crc32fast::hash(&chunk[4..]).to_be_bytes());
            png.splice(33..33, chunk);
        }
        png
    } else {
        let mut webp = Vec::new();
        let mut encoder = image_webp::WebPEncoder::new(&mut webp);
        if let Some(exif) = exif {
            encoder.set_exif_metadata(exif.to_vec());
        }
        encoder
            .encode(samples, 3, 2, image_webp::ColorType::Rgb8)
            .unwrap();
        webp
    }
}

#[test]
fn invalid_exif_orientation_is_identity_for_png_and_webp() {
    let samples: Vec<u8> = (0..18).map(|n| 13 * n).collect();
    let good = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec();
    let mut wrong_type = good.clone();
    wrong_type[12..14].copy_from_slice(&4u16.to_le_bytes());
    let mut multiple = good.clone();
    multiple[14..18].copy_from_slice(&2u32.to_le_bytes());
    let mut both = multiple.clone();
    both[12..14].copy_from_slice(&4u16.to_le_bytes());
    let mut outside = good.clone();
    outside[18] = 9;
    let mut bad_directory = good.clone();
    bad_directory[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    let cases = [
        wrong_type,
        multiple,
        both,
        outside,
        bad_directory,
        good[..22].to_vec(),
    ];
    for format in ["png", "webp"] {
        let name = format!("page.{format}");
        let plain = encode(format, &samples, None);
        for workers in [1, 2] {
            let baseline = combined(&name, &plain, workers);
            for exif in &cases {
                let image = encode(format, &samples, Some(exif));
                assert_eq!(
                    combined(&name, &image, workers),
                    baseline,
                    "{format}: {exif:?}"
                );
            }
        }
    }
}
