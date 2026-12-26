use super::*;
use std::io::{Read, Seek, SeekFrom};

#[derive(Clone, Copy)]
pub(crate) struct StreamData {
    pub(crate) offset: u64,
    pub(crate) len: u64,
}

pub(crate) enum TiffColorSpace {
    Gray,
    Rgb,
    Cmyk,
    Indexed(Vec<u8>),
}
impl TiffColorSpace {
    fn base(&self) -> &'static str {
        match self {
            Self::Gray => "DeviceGray",
            Self::Rgb | Self::Indexed(_) => "DeviceRGB",
            Self::Cmyk => "DeviceCMYK",
        }
    }
    fn channels(&self) -> usize {
        match self {
            Self::Gray | Self::Indexed(_) => 1,
            Self::Rgb => 3,
            Self::Cmyk => 4,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum TiffStreamCodec {
    /// One continuous zlib stream. predictor=true means PNG Up with one
    /// filter byte per packed row; invert is the original WhiteIsZero mapping.
    Flate {
        predictor: bool,
        invert: bool,
    },
    /// One complete frame in the existing canonical PBM polarity.
    CcittG4,
    Jbig2,
    /// A complete validated modern TIFF JPEG frame: grayscale has no
    /// transform; RGB and YCbCr supply the decoder's explicit transform.
    Jpeg {
        color_transform: Option<bool>,
    },
}
pub(crate) struct TiffAlpha {
    pub(crate) data: StreamData,
    pub(crate) bits_per_component: u8,
    pub(crate) predictor: bool,
    pub(crate) associated: bool,
}
/// Exactly one painted image for a complete TIFF frame; the optional opacity
/// stream is a soft mask, never an independently painted XObject. Dimensions
/// and DPI are physically oriented; orientation must be 1. The caller owns the spill.
pub(crate) struct StreamedTiffPage {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) dpi_x: f64,
    pub(crate) dpi_y: f64,
    pub(crate) orientation: u16,
    pub(crate) color_space: TiffColorSpace,
    pub(crate) icc_profile: Option<Vec<u8>>,
    pub(crate) bits_per_component: u8,
    pub(crate) codec: TiffStreamCodec,
    pub(crate) data: StreamData,
    pub(crate) alpha: Option<TiffAlpha>,
}

fn valid_region(data: StreamData, len: u64) -> bool {
    data.len > 0
        && data
            .offset
            .checked_add(data.len)
            .is_some_and(|end| end <= len)
}

fn natural_size(page: &StreamedTiffPage, source_len: u64) -> Result<PdfPageSize> {
    if page.width == 0
        || page.height == 0
        || page.orientation != 1
        || !page.dpi_x.is_finite()
        || page.dpi_x <= 0.0
        || !page.dpi_y.is_finite()
        || page.dpi_y <= 0.0
        || !matches!(page.bits_per_component, 1 | 2 | 4 | 8 | 16)
        || !valid_region(page.data, source_len)
    {
        return Err("Invalid streamed TIFF frame or spill range".into());
    }
    match page.codec {
        TiffStreamCodec::Flate { invert: true, .. }
            if !matches!(page.color_space, TiffColorSpace::Gray) =>
        {
            return Err("TIFF sample inversion requires grayscale".into())
        }
        TiffStreamCodec::CcittG4 | TiffStreamCodec::Jbig2
            if !matches!(page.color_space, TiffColorSpace::Gray)
                || page.bits_per_component != 1 =>
        {
            return Err("Bilevel TIFF codec requires one-bit grayscale".into())
        }
        TiffStreamCodec::Jpeg { color_transform }
            if page.bits_per_component != 8
                || page.alpha.is_some()
                || !matches!(
                    (&page.color_space, color_transform),
                    (TiffColorSpace::Gray, None) | (TiffColorSpace::Rgb, Some(_))
                ) =>
        {
            return Err("Invalid full-frame TIFF JPEG color or sample type".into())
        }
        _ => {}
    }
    if let TiffColorSpace::Indexed(palette) = &page.color_space {
        if page.bits_per_component > 8
            || palette.is_empty()
            || !palette.len().is_multiple_of(3)
            || palette.len() / 3 > (1usize << page.bits_per_component)
        {
            return Err("Invalid TIFF indexed color table".into());
        }
    }
    if let Some(alpha) = &page.alpha {
        if !matches!(alpha.bits_per_component, 8 | 16)
            || !valid_region(alpha.data, source_len)
            || matches!(page.color_space, TiffColorSpace::Indexed(_))
            || (alpha.associated
                && matches!(page.codec, TiffStreamCodec::Flate { invert: true, .. }))
        {
            return Err("Invalid TIFF alpha stream".into());
        }
    }
    let (w, h) = (
        f64::from(page.width) * 72.0 / page.dpi_x,
        f64::from(page.height) * 72.0 / page.dpi_y,
    );
    let size = PdfPageSize {
        width_points: w,
        height_points: h,
    };
    validate_page_size(&size)?;
    Ok(size)
}

pub(crate) fn spill_tiff_bilevel_payload<W: IoWrite + Seek>(
    bitmap: &PbmP4Image,
    sink: &mut W,
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<(TiffStreamCodec, StreamData)> {
    validate_image_mask(bitmap)?;
    cancel()?;
    let jbig2 = jbig2_codec::encode_pdf_generic_verified(Bilevel {
        width: bitmap.width,
        height: bitmap.height,
        rows: &bitmap.bitmap,
    });
    cancel()?;
    let chosen = match jbig2 {
        Ok(data) if jbig2_compression_is_sufficient(bitmap.bitmap.len(), data.len()) => {
            BilevelPayload::Jbig2(data)
        }
        other => {
            let fallback = encode_fallback_bilevel_payload(bitmap)?;
            cancel()?;
            match other {
                Ok(data) if data.len() < fallback.data().len() => BilevelPayload::Jbig2(data),
                _ => fallback,
            }
        }
    };
    let codec = match &chosen {
        BilevelPayload::Flate(_) => TiffStreamCodec::Flate {
            predictor: false,
            invert: true,
        },
        BilevelPayload::CcittG4(_) => TiffStreamCodec::CcittG4,
        BilevelPayload::Jbig2(_) => TiffStreamCodec::Jbig2,
        BilevelPayload::PdfJbig2 { .. } => unreachable!("fresh TIFF bilevel encoder"),
    };
    let offset = sink.stream_position()?;
    for chunk in chosen.data().chunks(32 * 1024) {
        cancel()?;
        sink.write_all(chunk)?;
    }
    Ok((
        codec,
        StreamData {
            offset,
            len: chosen.data().len() as u64,
        },
    ))
}

fn flate_filter(predictor: bool, invert: bool, channels: usize, bits: u8, width: u32) -> String {
    let mut result = "/Filter /FlateDecode".to_owned();
    if predictor {
        let _=write!(result," /DecodeParms << /Predictor 12 /Colors {channels} /BitsPerComponent {bits} /Columns {width} >>");
    }
    if invert {
        result.push_str(" /Decode [1 0]");
    }
    result
}

impl<W: IoWrite> PdfWriter<W> {
    pub(crate) fn add_streamed_tiff_page<R: Read + Seek + ?Sized>(
        &mut self,
        page: &StreamedTiffPage,
        source: &mut R,
        page_size: Option<&PdfPageSize>,
        placement: Option<&PdfImagePlacement>,
        rotation_degrees: u16,
        mut cancel: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        cancel()?;
        let natural_size = natural_size(page, source.seek(SeekFrom::End(0))?)?;
        let pdf15 = page.bits_per_component == 16
            || page
                .alpha
                .as_ref()
                .is_some_and(|a| a.bits_per_component == 16);
        self.add_image_page_with(
            ImagePageInfo{natural_size,color_space:page.color_space.base(),icc_profile:page.icc_profile.as_deref(),
                pdf15,has_mask:page.alpha.is_some()},
            page_size,placement,rotation_degrees,
            |writer,image,icc,mask|{
                let base=icc.map_or_else(||format!("/{}",page.color_space.base()),|n|format!("[/ICCBased {n} 0 R]"));
                let color_space=match &page.color_space {
                    TiffColorSpace::Indexed(palette)=>{
                        let mut lookup=String::with_capacity(palette.len()*2);
                        for byte in palette {let _=write!(lookup,"{byte:02x}");}
                        format!("[/Indexed {base} {} <{lookup}>]",palette.len()/3-1)
                    }
                    _=>base,
                };
                let (w,h,bits)=(page.width,page.height,page.bits_per_component);
                let filter=match page.codec{
                    TiffStreamCodec::Flate{predictor,invert}=>flate_filter(predictor,invert,page.color_space.channels(),bits,w),
                    TiffStreamCodec::CcittG4=>format!("/Decode [1 0] /Filter /CCITTFaxDecode /DecodeParms << /K -1 /Columns {w} /Rows {h} /BlackIs1 true /EndOfBlock false >>"),
                    TiffStreamCodec::Jbig2=>"/Filter /JBIG2Decode".to_owned(),
                    TiffStreamCodec::Jpeg { color_transform } => color_transform.map_or_else(
                        || "/Filter /DCTDecode".to_owned(),
                        |value| format!("/Filter /DCTDecode /DecodeParms << /ColorTransform {} >>", u8::from(value)),
                    ),
                };
                let smask=mask.map_or_else(String::new,|n|format!(" /SMask {n} 0 R"));
                let dict=format!("<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace {color_space} /BitsPerComponent {bits} {filter}{smask} /Length {} >>",page.data.len);
                writer.push_spilled_tiff_stream(image,&dict,source,page.data,&mut cancel)?;
                if let (Some(object),Some(alpha))=(mask,page.alpha.as_ref()){
                    let bits=alpha.bits_per_component;
                    let filter=flate_filter(alpha.predictor,false,1,bits,w);
                    let matte=if alpha.associated{format!(" /Matte [{}]","0 ".repeat(page.color_space.channels()).trim_end())}else{String::new()};
                    let dict=format!("<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent {bits} {filter}{matte} /Length {} >>",alpha.data.len);
                    writer.push_spilled_tiff_stream(object,&dict,source,alpha.data,&mut cancel)?;
                }
                Ok(())
            },
        )
    }

    fn push_spilled_tiff_stream<R: Read + Seek + ?Sized>(
        &mut self,
        object: usize,
        dict: &str,
        source: &mut R,
        region: StreamData,
        cancel: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let header = format!("{object} 0 obj\n");
        let start = b"\nstream\n";
        let end = b"\nendstream\nendobj\n";
        let last = self
            .bytes_written
            .checked_add(header.len() as u64)
            .and_then(|n| n.checked_add(dict.len() as u64))
            .and_then(|n| n.checked_add(start.len() as u64))
            .and_then(|n| n.checked_add(region.len))
            .and_then(|n| n.checked_add(end.len() as u64))
            .ok_or_else(|| pdf_offset_limit_error(None))?;
        ensure_safe_pdf_offset(last)?;
        source.seek(SeekFrom::Start(region.offset))?;
        self.record_object_offset(object);
        self.write_all(header.as_bytes())?;
        self.write_all(dict.as_bytes())?;
        self.write_all(start)?;
        let mut buffer = [0u8; 32 * 1024];
        let mut remaining = region.len;
        while remaining != 0 {
            cancel()?;
            let len = remaining.min(buffer.len() as u64) as usize;
            source.read_exact(&mut buffer[..len])?;
            self.write_all(&buffer[..len])?;
            remaining -= len as u64;
        }
        self.write_all(end)?;
        Ok(())
    }
}

#[test]
fn streamed_tiff_strong_verified_jbig2_uses_existing_compression_gate() {
    let (width, height) = (256u32, 128u32);
    let row_stride = (width as usize).div_ceil(8);
    let bitmap = PbmP4Image {
        width,
        height,
        row_stride,
        bitmap: vec![0; row_stride * height as usize],
    };
    assert_eq!(bitmap.bitmap.len(), JBIG2_SKIP_FALLBACK_MIN_RAW_BYTES);
    let verified = jbig2_codec::encode_pdf_generic_verified(Bilevel {
        width,
        height,
        rows: &bitmap.bitmap,
    })
    .unwrap();
    let fallback = encode_fallback_bilevel_payload(&bitmap).unwrap();
    assert!(verified.len() * 4 <= bitmap.bitmap.len());
    assert!(
        fallback.data().len() < verified.len(),
        "fixture must distinguish exact-minimum from the established fast gate"
    );

    let mut spool = std::io::Cursor::new(Vec::new());
    let (codec, data) = spill_tiff_bilevel_payload(&bitmap, &mut spool, || Ok(())).unwrap();
    assert!(matches!(codec, TiffStreamCodec::Jbig2));
    assert_eq!((data.offset, data.len), (0, verified.len() as u64));
    assert_eq!(spool.get_ref(), &verified);
    let decoded = jbig2_codec::decode_pdf_generic_source(
        spool.get_ref(),
        jbig2_codec::DecodeLimits::new(u64::from(width) * u64::from(height)),
    )
    .unwrap();
    assert_eq!((decoded.width, decoded.height), (width, height));
    assert_eq!(decoded.rows, bitmap.bitmap);
}
