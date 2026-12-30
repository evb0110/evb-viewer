use hayro_jpeg2000::{DecodeSettings, DecoderContext, Image};

use crate::Result;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct JpxMetadata {
    pub dpi: Option<(f64, f64)>,
    pub width: u32,
    pub height: u32,
    pub components: u16,
    pub bits_per_component: u8,
}

pub(crate) const SIGNATURE_BOX: &[u8; 12] = b"\0\0\0\x0cjP  \r\n\x87\n";

fn be_u32(bytes: &[u8], offset: usize) -> Result<u32> {
    let value = bytes
        .get(offset..offset + 4)
        .ok_or("Truncated JPEG 2000 box")?;
    Ok(u32::from_be_bytes(value.try_into()?))
}

fn be_u64(bytes: &[u8], offset: usize) -> Result<u64> {
    let value = bytes
        .get(offset..offset + 8)
        .ok_or("Truncated JPEG 2000 extended box")?;
    Ok(u64::from_be_bytes(value.try_into()?))
}

fn walk_boxes(
    bytes: &[u8],
    start: usize,
    end: usize,
    mut visit: impl FnMut(&[u8; 4], usize, usize) -> Result<bool>,
) -> Result<bool> {
    let mut offset = start;
    while offset < end {
        let short_length = be_u32(bytes, offset)?;
        let box_type: &[u8; 4] = bytes
            .get(offset + 4..offset + 8)
            .ok_or("Truncated JPEG 2000 box type")?
            .try_into()?;
        let (header_length, box_length) = match short_length {
            0 => (8usize, end - offset),
            1 => {
                let extended = usize::try_from(be_u64(bytes, offset + 8)?)
                    .map_err(|_| "JPEG 2000 box is too large")?;
                (16usize, extended)
            }
            value => (8usize, value as usize),
        };
        if box_length < header_length {
            return Err("Invalid JPEG 2000 box length".into());
        }
        let box_end = offset
            .checked_add(box_length)
            .filter(|value| *value <= end)
            .ok_or("JPEG 2000 box exceeds its container")?;
        if visit(box_type, offset + header_length, box_end)? {
            return Ok(true);
        }
        offset = box_end;
    }
    Ok(false)
}

// JP2 stores vertical then horizontal samples per metre, with signed decimal exponents.
fn resolution(data: &[u8]) -> Option<(f64, f64)> {
    let ([vn, vd, hn, hd, exponents], []) = data.as_chunks::<2>() else {
        return None;
    };
    let axis = |n, d, exp: u8| {
        let dpi = f64::from(u16::from_be_bytes(n)) / f64::from(u16::from_be_bytes(d))
            * 10f64.powi(i32::from(exp as i8))
            * 0.0254;
        (0.5..=f64::from(u32::MAX)).contains(&dpi).then_some(dpi)
    };
    Some((axis(*hn, *hd, exponents[1])?, axis(*vn, *vd, exponents[0])?))
}

pub(crate) fn parse_jpx_metadata(bytes: &[u8]) -> Result<JpxMetadata> {
    if bytes.get(..SIGNATURE_BOX.len()) != Some(SIGNATURE_BOX) {
        return Err("Invalid JPEG 2000 JP2 signature".into());
    }
    let mut metadata = None;
    let mut dpi = None;
    walk_boxes(
        bytes,
        SIGNATURE_BOX.len(),
        bytes.len(),
        |box_type, start, end| {
            if box_type != b"jp2h" {
                return Ok(false);
            }
            walk_boxes(bytes, start, end, |child_type, child_start, child_end| {
                if child_type == b"res " {
                    walk_boxes(bytes, child_start, child_end, |kind, start, end| {
                        if kind == b"resc" || (kind == b"resd" && dpi.is_none()) {
                            dpi = resolution(&bytes[start..end]).or(dpi);
                        }
                        Ok(false)
                    })?;
                }
                if child_type != b"ihdr" {
                    return Ok(false);
                }
                if child_end.saturating_sub(child_start) < 14 {
                    return Err("Truncated JPEG 2000 image header".into());
                }
                let height = be_u32(bytes, child_start)?;
                let width = be_u32(bytes, child_start + 4)?;
                let components =
                    u16::from_be_bytes(bytes[child_start + 8..child_start + 10].try_into()?);
                let encoded_bpc = bytes[child_start + 10];
                if encoded_bpc == 255 {
                    return Err("Variable JPEG 2000 component depths are unsupported".into());
                }
                let bits_per_component = (encoded_bpc & 0x7f).saturating_add(1);
                metadata = Some(JpxMetadata {
                    dpi: None,
                    width,
                    height,
                    components,
                    bits_per_component,
                });
                Ok(false)
            })?;
            Ok(metadata.is_some())
        },
    )?;
    let mut metadata = metadata.ok_or("JPEG 2000 JP2 image header is missing")?;
    if metadata.width == 0 || metadata.height == 0 {
        return Err("JPEG 2000 dimensions must be positive".into());
    }
    if !matches!(metadata.components, 1 | 3) {
        return Err(format!(
            "Unsupported JPEG 2000 component count: {}",
            metadata.components
        )
        .into());
    }
    if metadata.bits_per_component != 8 {
        return Err(format!(
            "Unsupported JPEG 2000 component depth: {}",
            metadata.bits_per_component
        )
        .into());
    }
    metadata.dpi = dpi;
    Ok(metadata)
}

pub(crate) fn validate_jpx_codestream(
    bytes: &[u8],
    metadata: JpxMetadata,
) -> Result<Option<Vec<u8>>> {
    let settings = DecodeSettings {
        strict: true,
        ..DecodeSettings::default()
    };
    let image = Image::new(bytes, &settings)
        .map_err(|error| format!("JPEG 2000 payload is not decodable: {error}"))?;
    if image.width() != metadata.width
        || image.height() != metadata.height
        || image.original_bit_depth() != metadata.bits_per_component
        || image.has_alpha()
        || u16::from(image.color_space().num_channels()) != metadata.components
    {
        return Err("JPEG 2000 codestream does not match its image header".into());
    }
    let mut context = DecoderContext::default();
    let decoded = image
        .decode(&mut context)
        .map_err(|error| format!("JPEG 2000 payload is not decodable: {error}"))?;
    decoded
        .data_u8()
        .map(|_| match image.color_space() {
            hayro_jpeg2000::ColorSpace::Icc { profile, .. } => Some(profile.clone()),
            _ => None,
        })
        .map_err(|error| format!("JPEG 2000 payload is not decodable: {error}").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_jp2_bytes() {
        assert!(parse_jpx_metadata(b"not a jp2").is_err());
    }
}
