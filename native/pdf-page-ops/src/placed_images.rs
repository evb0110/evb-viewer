use super::*;
use base64::Engine;
use sha2::{Digest, Sha256};

pub(crate) const MAX_PLACED_IMAGE_BYTES: u64 = 128 * 1024 * 1024;
pub(crate) const MAX_PLACED_IMAGE_AGGREGATE_BYTES: u64 = 512 * 1024 * 1024;
const PLACED_IMAGE_READ_CHUNK_BYTES: usize = 64 * 1024;

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    digest_hex(&Sha256::digest(bytes))
}

pub(crate) fn validate_placed_image_payloads(images: &[PlacedImage]) -> Result<Vec<Vec<u8>>> {
    validate_placed_image_payloads_with_limits_and_open(
        images,
        MAX_PLACED_IMAGE_BYTES,
        MAX_PLACED_IMAGE_AGGREGATE_BYTES,
        |path| File::open(path),
    )
}

/// Validates and hydrates placed images backed by `evb_host` file sources
/// (`bytes_source_index: Some(idx)`) before `append_native_mutations_to_source`
/// runs, keeping image payloads out of the JSON request buffer and checking
/// per-image and aggregate byte ceilings before reading.
pub(crate) fn hydrate_placed_images_from_host_sources<S: ByteSource>(
    images: &[PlacedImage],
    source_len: impl Fn(u32) -> Result<u64>,
    open_source: impl Fn(u32) -> S,
) -> Result<()> {
    if !images
        .iter()
        .any(|image| image.bytes_source_index.is_some())
    {
        return Ok(());
    }
    let mut aggregate_bytes = 0u64;
    let mut lengths = Vec::with_capacity(images.len());
    for image in images {
        if image.byte_length == 0 || image.byte_length > MAX_PLACED_IMAGE_BYTES {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Invalid placed image byte length",
            ));
        }
        if image.sha256.len() != 64 {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "Placed image sidecar hash does not match its manifest",
            ));
        }
        let image_len = if let Some(index) = image.bytes_source_index {
            if image.bytes_base64.is_some() || !image.bytes_path.as_os_str().is_empty() {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "Placed image must have exactly one source",
                ));
            }
            source_len(index)?
        } else if let Some(encoded) = &image.bytes_base64 {
            if !image.bytes_path.as_os_str().is_empty()
                || encoded.len() as u64 != image.byte_length.div_ceil(3) * 4
            {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "Placed image must have exactly one source with matching encoded length",
                ));
            }
            image.byte_length
        } else {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "Placed image source is missing",
            ));
        };
        if image_len == 0 || image_len > MAX_PLACED_IMAGE_BYTES {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Invalid placed image byte length",
            ));
        }
        if image_len != image.byte_length {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "Placed image sidecar byte length does not match its manifest",
            ));
        }
        aggregate_bytes = aggregate_bytes.saturating_add(image_len);
        if aggregate_bytes > MAX_PLACED_IMAGE_AGGREGATE_BYTES {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                format!(
                    "Placed images exceed the {MAX_PLACED_IMAGE_AGGREGATE_BYTES}-byte aggregate admission ceiling"
                ),
            ));
        }
        lengths.push(image_len);
    }

    let mut decoded_bytes = 0_u64;
    for (image, admitted_len) in images.iter().zip(lengths) {
        let capacity = usize::try_from(admitted_len).map_err(|_| {
            domain_error(
                NativeErrorCode::TooLarge,
                "Invalid placed image byte length",
            )
        })?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(capacity).map_err(|_| {
            domain_error(
                NativeErrorCode::TooLarge,
                "Invalid placed image byte length",
            )
        })?;
        if let Some(index) = image.bytes_source_index {
            let source = open_source(index);
            let mut hasher = Sha256::new();
            let mut offset = 0u64;
            let mut chunk = [0u8; PLACED_IMAGE_READ_CHUNK_BYTES];
            while offset < admitted_len {
                let want = (admitted_len - offset).min(chunk.len() as u64) as usize;
                source
                    .read_at(offset, &mut chunk[..want])
                    .map_err(io_domain_error)?;
                hasher.update(&chunk[..want]);
                bytes.extend_from_slice(&chunk[..want]);
                offset += want as u64;
            }
            let digest = digest_hex(&hasher.finalize());
            if !digest.eq_ignore_ascii_case(&image.sha256) {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "Placed image sidecar hash does not match its manifest",
                ));
            }
        } else if let Some(encoded) = &image.bytes_base64 {
            base64::engine::general_purpose::STANDARD
                .decode_vec(encoded, &mut bytes)
                .map_err(|_| {
                    domain_error(
                        NativeErrorCode::InvalidRequest,
                        "Invalid placed image base64",
                    )
                })?;
            if bytes.len() != capacity || !sha256_hex(&bytes).eq_ignore_ascii_case(&image.sha256) {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "Placed image inline payload does not match its manifest",
                ));
            }
        }
        decoded_bytes =
            decoded_bytes.saturating_add(placed_raster_decoded_bytes(&bytes, &image.mime_type)?);
        if decoded_bytes > MAX_PLACED_IMAGE_AGGREGATE_BYTES {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Placed images exceed the aggregate decoded-byte admission ceiling",
            ));
        }
        *image.validated_bytes.borrow_mut() = Some(bytes);
    }
    Ok(())
}

pub(crate) fn take_or_validate_placed_image_payloads(
    mutations: &NativeMutationsFile,
) -> Result<Vec<Vec<u8>>> {
    if mutations
        .placed_images
        .iter()
        .any(|image| image.validated_bytes.borrow().is_none())
    {
        validate_placed_images(&mutations.placed_images)?;
    }
    mutations
        .placed_images
        .iter()
        .map(|image| {
            image
                .validated_bytes
                .borrow_mut()
                .take()
                .ok_or_else(|| "Placed image validation cache is missing".into())
        })
        .collect()
}

pub(crate) fn validate_placed_image_payloads_with_limits_and_open(
    images: &[PlacedImage],
    max_image_bytes: u64,
    max_aggregate_bytes: u64,
    mut open: impl FnMut(&Path) -> std::io::Result<File>,
) -> Result<Vec<Vec<u8>>> {
    let mut admitted_lengths = Vec::with_capacity(images.len());
    let mut aggregate_bytes = 0u64;
    for image in images {
        if image.byte_length == 0 || image.byte_length > max_image_bytes {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Invalid placed image byte length",
            ));
        }
        if image.sha256.len() != 64 {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "Placed image sidecar hash does not match its manifest",
            ));
        }
        let image_len = if let Some(encoded) = &image.bytes_base64 {
            if !image.bytes_path.as_os_str().is_empty()
                || encoded.len() as u64 != image.byte_length.div_ceil(3) * 4
            {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "Placed image must have exactly one source with matching encoded length",
                ));
            }
            image.byte_length
        } else {
            fs::metadata(&image.bytes_path)?.len()
        };
        if image_len == 0 || image_len > max_image_bytes {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Invalid placed image byte length",
            ));
        }
        if image_len != image.byte_length {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "Placed image sidecar byte length does not match its manifest",
            ));
        }
        aggregate_bytes = aggregate_bytes.saturating_add(image_len);
        if aggregate_bytes > max_aggregate_bytes {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                format!(
                    "Placed images exceed the {max_aggregate_bytes}-byte aggregate admission ceiling"
                ),
            ));
        }
        admitted_lengths.push(image_len);
    }

    images
        .iter()
        .zip(admitted_lengths)
        .map(|(image, admitted_len)| {
            let capacity = usize::try_from(admitted_len).map_err(|_| {
                domain_error(
                    NativeErrorCode::TooLarge,
                    "Invalid placed image byte length",
                )
            })?;
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(capacity).map_err(|_| {
                domain_error(
                    NativeErrorCode::TooLarge,
                    "Invalid placed image byte length",
                )
            })?;
            if let Some(encoded) = &image.bytes_base64 {
                base64::engine::general_purpose::STANDARD
                    .decode_vec(encoded, &mut bytes)
                    .map_err(|_| {
                        domain_error(
                            NativeErrorCode::InvalidRequest,
                            "Invalid placed image base64",
                        )
                    })?;
                if bytes.len() != capacity
                    || !sha256_hex(&bytes).eq_ignore_ascii_case(&image.sha256)
                {
                    return Err(domain_error(
                        NativeErrorCode::InvalidRequest,
                        "Placed image inline payload does not match its manifest",
                    ));
                }
                return Ok(bytes);
            }
            let mut reader = open(&image.bytes_path)?.take(admitted_len.saturating_add(1));
            let mut hasher = Sha256::new();
            let mut chunk = [0u8; PLACED_IMAGE_READ_CHUNK_BYTES];
            loop {
                let read = reader.read(&mut chunk)?;
                if read == 0 {
                    break;
                }
                let next_len = bytes.len().saturating_add(read);
                if next_len > capacity {
                    return Err(domain_error(
                        NativeErrorCode::InvalidRequest,
                        "Placed image sidecar byte length does not match its manifest",
                    ));
                }
                hasher.update(&chunk[..read]);
                bytes.extend_from_slice(&chunk[..read]);
            }
            if bytes.len() != capacity {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "Placed image sidecar byte length does not match its manifest",
                ));
            }
            let digest = digest_hex(&hasher.finalize());
            if !digest.eq_ignore_ascii_case(&image.sha256) {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    "Placed image sidecar hash does not match its manifest",
                ));
            }
            Ok(bytes)
        })
        .collect()
}

pub(crate) struct JpegInfo {
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) components: u8,
}

pub(crate) struct PlacedImageGeometry {
    pub(crate) rect: PdfRect,
    pub(crate) bbox_width: f64,
    pub(crate) bbox_height: f64,
    pub(crate) image_x: f64,
    pub(crate) image_y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
    pub(crate) rotation_degrees: f64,
    pub(crate) source_rotation: f64,
}

pub(crate) fn parse_jpeg_info(bytes: &[u8]) -> Result<JpegInfo> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err("Placed image is not a JPEG file".into());
    }

    let mut offset = 2usize;
    while offset + 3 < bytes.len() {
        if bytes[offset] != 0xFF {
            offset += 1;
            continue;
        }
        while offset < bytes.len() && bytes[offset] == 0xFF {
            offset += 1;
        }
        if offset >= bytes.len() {
            break;
        }
        let marker = bytes[offset];
        offset += 1;
        if marker == 0xD9 {
            break;
        }
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if offset + 2 > bytes.len() {
            break;
        }
        let segment_len = u16::from_be_bytes([bytes[offset], bytes[offset + 1]]) as usize;
        if segment_len < 2 || offset + segment_len > bytes.len() {
            return Err("Invalid JPEG segment length".into());
        }
        let segment_start = offset + 2;
        let segment_end = offset + segment_len;
        if is_jpeg_start_of_frame_marker(marker) {
            if segment_end < segment_start + 6 {
                return Err("Invalid JPEG frame header".into());
            }
            let precision = bytes[segment_start];
            let height = u16::from_be_bytes([bytes[segment_start + 1], bytes[segment_start + 2]]);
            let width = u16::from_be_bytes([bytes[segment_start + 3], bytes[segment_start + 4]]);
            let components = bytes[segment_start + 5];
            if precision != 8 || width == 0 || height == 0 || !matches!(components, 1 | 3) {
                return Err(domain_error(
                    NativeErrorCode::UnsupportedFilter,
                    "Unsupported JPEG color format",
                ));
            }
            return Ok(JpegInfo {
                width,
                height,
                components,
            });
        }
        offset = segment_end;
    }

    Err("JPEG dimensions were not found".into())
}

pub(crate) fn is_jpeg_start_of_frame_marker(marker: u8) -> bool {
    matches!(
        marker,
        0xC0 | 0xC1 | 0xC2 | 0xC3 | 0xC5 | 0xC6 | 0xC7 | 0xC9 | 0xCA | 0xCB | 0xCD | 0xCE | 0xCF
    )
}

pub(crate) fn placed_image_annotation_name(
    image: &PlacedImage,
    index: usize,
    chunk_index: u32,
    modified_at: &str,
) -> String {
    if let Some(stable_key) = image.stable_key.as_deref() {
        return stable_key.trim().to_string();
    }
    let global_index = u64::from(chunk_index)
        .saturating_mul(MAX_PLACED_IMAGE_MUTATIONS as u64)
        .saturating_add(index as u64);
    format!("{}:{}:{}", image.page_index, global_index, modified_at)
}

pub(crate) fn placed_image_names_match(actual: &str, expected: &str) -> bool {
    annotation_names_match(actual, expected, &["placed-image-native:"])
}

const PLACED_IMAGE_MARKER_KEY: &[u8] = b"EVBPlacedImage";

/// A generated placed-image stamp carries a private marker. The legacy
/// prefixed identity remains an ownership signal for files written before the
/// marker existed, but an arbitrary Stamp appearance graph is not enough to
/// claim its image resources.
pub(crate) fn is_managed_placed_image_stamp(dict: &Dictionary) -> bool {
    dict.get(PLACED_IMAGE_MARKER_KEY)
        .ok()
        .and_then(|value| value.as_bool().ok())
        == Some(true)
        || read_annotation_name(dict).is_some_and(|name| name.starts_with("placed-image-native:"))
}

pub(crate) fn placed_image_chunk_index(mutations: &NativeMutationsFile) -> u32 {
    mutations
        .continuation
        .as_ref()
        .filter(|continuation| {
            continuation.family == NativeMutationContinuationFamily::PlacedImages
        })
        .map_or(0, |continuation| continuation.chunk_index)
}

pub(crate) fn placed_image_geometry(
    image: &PlacedImage,
    page_view: PdfRect,
    page_rotation: i64,
) -> Result<PlacedImageGeometry> {
    if image
        .rotation_degrees
        .is_some_and(|degrees| !degrees.is_finite())
    {
        return Err("Invalid placed image rotation".into());
    }
    let pdf_rect = marker_rect_to_pdf_rect_unbounded(
        MarkerRect {
            left: image.x,
            top: image.y,
            width: image.width,
            height: image.height,
        },
        page_view,
        page_rotation,
    )?;
    let base_width = pdf_rect.width();
    let base_height = pdf_rect.height();
    let (width, height) = if matches!(normalize_page_rotation(page_rotation), 90 | 270) {
        (base_height, base_width)
    } else {
        (base_width, base_height)
    };
    if width <= 0.0 || height <= 0.0 {
        return Err("Invalid placed image dimensions".into());
    }

    let source_rotation = image.rotation_degrees.unwrap_or(0.0).rem_euclid(360.0);
    let rotation_degrees = normalize_page_rotation(page_rotation) as f64 - source_rotation;
    let radians = rotation_degrees.to_radians();
    let abs_cos = radians.cos().abs();
    let abs_sin = radians.sin().abs();
    let bbox_width = (width * abs_cos) + (height * abs_sin);
    let bbox_height = (width * abs_sin) + (height * abs_cos);
    let bbox_center_x = bbox_width / 2.0;
    let bbox_center_y = bbox_height / 2.0;
    let cos = radians.cos();
    let sin = radians.sin();
    let rotated_half_width = ((width / 2.0) * cos) - ((height / 2.0) * sin);
    let rotated_half_height = ((width / 2.0) * sin) + ((height / 2.0) * cos);
    let image_x = bbox_center_x - rotated_half_width;
    let image_y = bbox_center_y - rotated_half_height;
    let center_x = (pdf_rect.x1 + pdf_rect.x2) / 2.0;
    let center_y = (pdf_rect.y1 + pdf_rect.y2) / 2.0;
    let rect = PdfRect {
        x1: center_x - bbox_width / 2.0,
        y1: center_y - bbox_height / 2.0,
        x2: center_x + bbox_width / 2.0,
        y2: center_y + bbox_height / 2.0,
    };
    let tolerance = page_view.width().max(page_view.height()) * 1e-6;
    if rect.x1 < page_view.x1 - tolerance
        || rect.y1 < page_view.y1 - tolerance
        || rect.x2 > page_view.x2 + tolerance
        || rect.y2 > page_view.y2 + tolerance
    {
        return Err("Placed image rotated footprint exceeds the page bounds".into());
    }
    Ok(PlacedImageGeometry {
        rect,
        bbox_width,
        bbox_height,
        image_x,
        image_y,
        width,
        height,
        rotation_degrees,
        source_rotation,
    })
}

pub(crate) fn pdf_content_number(value: f64) -> String {
    let rounded = value.round();
    if (value - rounded).abs() < 0.000_001 {
        return format!("{rounded:.0}");
    }
    let mut formatted = format!("{value:.6}");
    while formatted.contains('.') && formatted.ends_with('0') {
        formatted.pop();
    }
    if formatted.ends_with('.') {
        formatted.pop();
    }
    formatted
}

pub(crate) fn build_jpeg_image_stream(bytes: Vec<u8>, info: &JpegInfo) -> Stream {
    let mut dict = Dictionary::new();
    dict.set("Type", Object::Name(b"XObject".to_vec()));
    dict.set("Subtype", Object::Name(b"Image".to_vec()));
    dict.set("Width", Object::Integer(i64::from(info.width)));
    dict.set("Height", Object::Integer(i64::from(info.height)));
    dict.set("BitsPerComponent", Object::Integer(8));
    dict.set(
        "ColorSpace",
        Object::Name(match info.components {
            1 => b"DeviceGray".to_vec(),
            _ => b"DeviceRGB".to_vec(),
        }),
    );
    dict.set("Filter", Object::Name(b"DCTDecode".to_vec()));
    Stream::new(dict, bytes)
}

pub(crate) fn build_placed_image_appearance_stream(
    image_ref: ObjectId,
    geometry: &PlacedImageGeometry,
    image_name: &str,
) -> Stream {
    let radians = geometry.rotation_degrees.to_radians();
    let a = geometry.width * radians.cos();
    let b = geometry.width * radians.sin();
    let c = -geometry.height * radians.sin();
    let d = geometry.height * radians.cos();
    let content = format!(
        "q\n{} {} {} {} {} {} cm\n/{image_name} Do\nQ\n",
        pdf_content_number(a),
        pdf_content_number(b),
        pdf_content_number(c),
        pdf_content_number(d),
        pdf_content_number(geometry.image_x),
        pdf_content_number(geometry.image_y),
    )
    .into_bytes();

    let mut xobjects = Dictionary::new();
    xobjects.set(image_name, Object::Reference(image_ref));
    let mut resources = Dictionary::new();
    resources.set("XObject", Object::Dictionary(xobjects));

    let mut dict = Dictionary::new();
    dict.set("Type", Object::Name(b"XObject".to_vec()));
    dict.set("Subtype", Object::Name(b"Form".to_vec()));
    dict.set(
        "BBox",
        Object::Array(vec![
            Object::Integer(0),
            Object::Integer(0),
            number_object(geometry.bbox_width),
            number_object(geometry.bbox_height),
        ]),
    );
    dict.set(
        "Matrix",
        Object::Array(vec![
            Object::Integer(1),
            Object::Integer(0),
            Object::Integer(0),
            Object::Integer(1),
            Object::Integer(0),
            Object::Integer(0),
        ]),
    );
    dict.set("Resources", Object::Dictionary(resources));
    Stream::new(dict, content)
}

pub(crate) fn build_placed_image_stamp_dict(
    image: &PlacedImage,
    geometry: &PlacedImageGeometry,
    appearance_ref: ObjectId,
    index: usize,
    chunk_index: u32,
    modified_at: &str,
) -> Dictionary {
    let mut ap_dict = Dictionary::new();
    ap_dict.set("N", Object::Reference(appearance_ref));

    let mut dict = Dictionary::new();
    dict.set("Type", Object::Name(b"Annot".to_vec()));
    dict.set("Subtype", Object::Name(b"Stamp".to_vec()));
    dict.set("Rect", rect_object(geometry.rect));
    dict.set(
        "EVBImageRotation",
        Object::string_literal(geometry.source_rotation.to_string()),
    );
    dict.set("AP", Object::Dictionary(ap_dict));
    dict.set("F", Object::Integer(4));
    dict.set(
        "NM",
        Object::String(
            encode_pdf_text_string(&placed_image_annotation_name(
                image,
                index,
                chunk_index,
                modified_at,
            )),
            StringFormat::Hexadecimal,
        ),
    );
    if let Some(author) = image.author.as_deref() {
        dict.set(
            "T",
            Object::String(encode_pdf_text_string(author), StringFormat::Hexadecimal),
        );
    }
    dict.set("Name", Object::Name(b"Approved".to_vec()));
    dict.set(PLACED_IMAGE_MARKER_KEY, Object::Boolean(true));
    dict.set("M", Object::string_literal(modified_at.as_bytes().to_vec()));
    dict
}

pub(crate) fn resolve_placed_image_target(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
    image: &PlacedImage,
    expected_name: &str,
) -> Result<Option<ObjectId>> {
    let annots = get_page_annots(document, page_id)?;
    if let Some(annotation_id) = image.annotation_id.as_deref() {
        let object_id =
            parse_pdf_object_ref(annotation_id).ok_or("Invalid placed image annotation id")?;
        if !annots
            .iter()
            .any(|annotation| annotation.as_reference().ok() == Some(object_id))
        {
            return Err("Placed image annotation is not owned by the requested page".into());
        }
        let dict = document.dictionary(object_id)?;
        if annotation_subtype(dict) != "stamp" {
            return Err("Placed image target is not a Stamp annotation".into());
        }
        if image.stable_key.is_some() {
            if let Some(name) = read_annotation_name(dict) {
                if !placed_image_names_match(&name, expected_name) {
                    return Err(
                        "Placed image stable identity does not match the target Stamp".into(),
                    );
                }
            }
        }
        return Ok(Some(object_id));
    }

    let matches = annots
        .iter()
        .filter_map(|annotation| annotation.as_reference().ok())
        .filter(|object_id| {
            document
                .dictionary(*object_id)
                .ok()
                .filter(|dict| annotation_subtype(dict) == "stamp")
                .and_then(|dict| dict.get(b"NM").ok())
                .and_then(pdf_string_to_text)
                .is_some_and(|name| placed_image_names_match(&name, expected_name))
        })
        .collect::<Vec<_>>();
    if matches.len() > 1 {
        return Err("Placed image stable identity matched more than one Stamp annotation".into());
    }
    Ok(matches.first().copied())
}

pub(crate) fn placed_image_appearance_refs(
    document: &impl PdfObjectSource,
    stamp_ref: ObjectId,
) -> Option<(ObjectId, ObjectId)> {
    let stamp = document.dictionary(stamp_ref).ok()?;
    let graph = discover_stamp_image_graph(document, stamp).ok()?;
    Some((graph.appearance_id(), graph.image_id))
}

fn push_children<'a>(object: &'a Object, pending: &mut Vec<&'a Object>) {
    match object {
        Object::Array(values) => pending.extend(values),
        Object::Dictionary(dictionary) => {
            pending.extend(dictionary.iter().map(|(_, value)| value));
        }
        Object::Stream(stream) => pending.extend(stream.dict.iter().map(|(_, value)| value)),
        _ => {}
    }
}

/// The appearance objects of the edited stamps that the live catalog cannot
/// reach without one stamp's AP edge. This counts foreign annotations, page
/// XObjects and the other edited stamps. An incomplete structural source cannot
/// prove exclusivity and copies instead.
struct PrivateStampResources {
    /// The edited stamp whose AP edge alone reaches an object, `None` for several.
    owners: HashMap<ObjectId, Option<ObjectId>>,
    /// The owner of the missing objects, which hide what every other stamp shares.
    missing: Option<Option<ObjectId>>,
}

impl PrivateStampResources {
    /// One walk of the catalog for all `stamps`, then one of each stamp's appearance.
    fn find(document: &impl PdfObjectSource, stamps: &HashSet<ObjectId>) -> Option<Self> {
        if stamps.is_empty() {
            return None;
        }
        let root = Object::Reference(document.root_id().ok()?);
        let mut pending = vec![&root];
        let mut live = HashSet::new();
        while let Some(object) = pending.pop() {
            let Object::Reference(id) = object else {
                push_children(object, &mut pending);
                continue;
            };
            if !live.insert(*id) {
                continue;
            }
            let object = document.stored_object(*id)?;
            if stamps.contains(id) {
                let dictionary = object.as_dict().ok()?;
                pending.extend(
                    dictionary
                        .iter()
                        .filter(|(key, _)| key.as_slice() != b"AP")
                        .map(|(_, value)| value),
                );
            } else {
                pending.push(object);
            }
        }

        let mut found = Self {
            owners: HashMap::new(),
            missing: None,
        };
        for &stamp in stamps {
            let dictionary = document.stored_object(stamp)?.as_dict().ok()?;
            pending.extend(dictionary.get(b"AP").ok());
            while let Some(object) = pending.pop() {
                let Object::Reference(id) = object else {
                    push_children(object, &mut pending);
                    continue;
                };
                if live.contains(id) {
                    continue;
                }
                let owner = match found.owners.get(id) {
                    None => Some(stamp),
                    // Its own again, or known to be shared with all it reaches.
                    Some(owner) if owner.is_none_or(|owner| owner == stamp) => continue,
                    Some(_) => None,
                };
                found.owners.insert(*id, owner);
                match document.stored_object(*id) {
                    Some(object) => pending.push(object),
                    None => {
                        let alone = found.missing.is_none_or(|owner| owner == Some(stamp));
                        found.missing = Some(owner.filter(|_| alone));
                    }
                }
            }
        }
        Some(found)
    }

    fn contains(&self, stamp: ObjectId, object: ObjectId) -> bool {
        self.owners.get(&object) == Some(&Some(stamp))
            && self.missing.is_none_or(|owner| owner == Some(stamp))
    }
}

fn patch_placed_image_stamp_dict(
    dict: &mut Dictionary,
    geometry: &PlacedImageGeometry,
    appearance_ref: ObjectId,
    expected_name: &str,
    modified_at: &str,
    author: Option<&str>,
) {
    let mut ap_dict = Dictionary::new();
    ap_dict.set("N", Object::Reference(appearance_ref));
    if let Some(author) = author {
        dict.set(
            "T",
            Object::String(encode_pdf_text_string(author), StringFormat::Hexadecimal),
        );
    }
    dict.set("EVBPlacedImage", Object::Boolean(true));
    dict.remove(b"Rotate");
    dict.set("Rect", rect_object(geometry.rect));
    dict.set(
        "EVBImageRotation",
        Object::string_literal(geometry.source_rotation.to_string()),
    );
    dict.set("AP", Object::Dictionary(ap_dict));
    let flags = dict
        .get(b"F")
        .ok()
        .and_then(|value| value.as_i64().ok())
        .unwrap_or(0);
    dict.set("F", Object::Integer(flags | 4));
    if read_annotation_name(dict).is_none() {
        write_annotation_name(dict, expected_name);
    }
    dict.set("M", Object::string_literal(modified_at.as_bytes().to_vec()));
}

pub(crate) fn apply_placed_images(
    document: &mut impl PdfObjectStore,
    images: &[PlacedImage],
    image_bytes: Vec<Vec<u8>>,
    chunk_index: u32,
    modified_at: &str,
    identity_bindings: &mut Option<&mut Vec<AnnotationIdentityBinding>>,
) -> Result<()> {
    if images.is_empty() {
        return Ok(());
    }

    let located = document.located_pages().cloned();
    let pages = PageLookup::new(document, located.as_ref())?;
    if images.len() != image_bytes.len() {
        return Err("Placed image validation cache does not match its manifest".into());
    }
    let mut image_pages = Vec::with_capacity(images.len());
    let mut annotation_indexes = HashMap::new();
    for image in images {
        let page_number = image
            .page_index
            .checked_add(1)
            .ok_or("Invalid placed image page index")?;
        let page_id = pages.page_id(document, page_number)?;
        if let std::collections::hash_map::Entry::Vacant(entry) = annotation_indexes.entry(page_id)
        {
            entry.insert(build_page_annotation_index(document, page_id)?.0);
        }
        image_pages.push(page_id);
    }
    let mut edited = HashSet::new();
    for (index, (image, page_id)) in images.iter().zip(&image_pages).enumerate() {
        let expected_name = placed_image_annotation_name(image, index, chunk_index, modified_at);
        edited.extend(resolve_placed_image_target(
            document,
            *page_id,
            image,
            &expected_name,
        )?);
    }
    let private_resources = PrivateStampResources::find(document, &edited);
    for (index, ((image, image_bytes), page_id)) in
        images.iter().zip(image_bytes).zip(image_pages).enumerate()
    {
        let page_view = resolve_page_view(document, page_id)?;
        let page_rotation = resolve_page_rotation(document, page_id)?;
        let geometry = placed_image_geometry(image, page_view, page_rotation)?;
        let expected_name = placed_image_annotation_name(image, index, chunk_index, modified_at);
        let existing_stamp_ref =
            resolve_placed_image_target(document, page_id, image, &expected_name)?;
        let existing_appearance = existing_stamp_ref
            .and_then(|stamp_ref| placed_image_appearance_refs(document, stamp_ref));
        let private = existing_stamp_ref
            .zip(existing_appearance)
            .zip(private_resources.as_ref())
            .map(|((stamp, (appearance, image)), private)| {
                (
                    private.contains(stamp, appearance),
                    private.contains(stamp, image),
                )
            })
            .unwrap_or((false, false));
        let (mut image_stream, mask_stream) = build_placed_raster_streams(image_bytes, image)?;
        if let Some(mask) = mask_stream {
            image_stream
                .dict
                .set("SMask", Object::Reference(document.add_object(mask)));
        }
        let image_ref = if let Some((_, image_ref)) = existing_appearance.filter(|_| private.1) {
            document.put_object(image_ref, Object::Stream(image_stream));
            image_ref
        } else {
            document.add_object(image_stream)
        };
        let image_name = format!("Im{}", image_ref.0);
        let appearance_stream =
            build_placed_image_appearance_stream(image_ref, &geometry, &image_name);
        let appearance_ref =
            if let Some((appearance_ref, _)) = existing_appearance.filter(|_| private.0) {
                document.put_object(appearance_ref, Object::Stream(appearance_stream));
                appearance_ref
            } else {
                document.add_object(appearance_stream)
            };
        let stamp_ref = if let Some(stamp_ref) = existing_stamp_ref {
            let stamp_dict = document.dictionary_mut(stamp_ref)?;
            patch_placed_image_stamp_dict(
                stamp_dict,
                &geometry,
                appearance_ref,
                &expected_name,
                modified_at,
                image.author.as_deref(),
            );
            stamp_ref
        } else {
            let stamp_ref = document.new_object_id();
            let stamp_dict = build_placed_image_stamp_dict(
                image,
                &geometry,
                appearance_ref,
                index,
                chunk_index,
                modified_at,
            );
            document.put_object(stamp_ref, Object::Dictionary(stamp_dict));
            stamp_ref
        };
        if existing_stamp_ref.is_none() {
            report_stamp_identity_binding(identity_bindings, image, stamp_ref);
            annotation_indexes
                .get_mut(&page_id)
                .expect("Placed-image pages are indexed before mutation")
                .append_missing_refs(&[stamp_ref]);
        }
    }
    for (page_id, index) in annotation_indexes {
        write_page_annotation_index(document, page_id, index)?;
    }
    Ok(())
}

pub(crate) fn placed_image_geometry_probe(update: &PlacedImageGeometryUpdate) -> PlacedImage {
    PlacedImage {
        author: update.author.clone(),
        page_index: update.page_index,
        stable_key: update.stable_key.clone(),
        annotation_id: update.annotation_id.clone(),
        x: update.x,
        y: update.y,
        width: update.width,
        height: update.height,
        rotation_degrees: update.rotation_degrees,
        mime_type: "image/jpeg".to_string(),
        bytes_path: PathBuf::new(),
        bytes_base64: None,
        bytes_source_index: None,
        byte_length: 0,
        sha256: String::new(),
        validated_bytes: std::cell::RefCell::new(None),
    }
}

pub(crate) fn materialize_stamp_recovery_sources(
    incremental: &mut IncrementalDocument,
    streams: Option<StructuralSource<'_>>,
    updates: &[PlacedImageGeometryUpdate],
) -> Result<()> {
    let Some(streams) = streams else {
        return Ok(());
    };
    let mut seen = HashSet::new();
    let mut remaining = MAX_PLACED_IMAGE_AGGREGATE_BYTES as usize;
    for source in updates
        .iter()
        .filter_map(|update| update.source_image.as_ref())
    {
        let image_ref = (
            u32::try_from(source.object_number)?,
            u16::try_from(source.generation_number)?,
        );
        let mask = incremental
            .get_prev_documents()
            .get_object(image_ref)?
            .as_stream()?
            .dict
            .get(b"SMask")
            .ok()
            .and_then(|value| value.as_reference().ok());
        for reference in std::iter::once(image_ref).chain(mask) {
            if !seen.insert(reference) {
                continue;
            }
            if remaining == 0 {
                return Err("Stamp recovery sources exceed the aggregate byte ceiling".into());
            }
            incremental.materialize_base_stream(
                streams,
                reference,
                remaining.min(MAX_PLACED_IMAGE_BYTES as usize),
            )?;
            let size = incremental
                .get_prev_documents()
                .get_object(reference)?
                .as_stream()?
                .content
                .len();
            remaining = remaining
                .checked_sub(size)
                .ok_or("Stamp recovery sources exceed the aggregate byte ceiling")?;
        }
        validate_recovery_image(incremental, source)?;
    }
    Ok(())
}

/// Loads the existing appearance Form stream bytes of target stamps addressed
/// by geometry updates from `streams` separately from restore-only image
/// materialization, so rebuildability checks never mistake unread structural
/// placeholders for empty Forms.
pub(crate) fn materialize_stamp_appearance_forms(
    incremental: &mut IncrementalDocument,
    streams: StructuralSource<'_>,
    updates: &[PlacedImageGeometryUpdate],
) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let mut form_ids = Vec::new();
    {
        let document = &*incremental;
        let pages = PageLookup::new(document, document.located_pages())?;
        for update in updates {
            let Ok(page_number) = mutation_page_number(update.page_index) else {
                continue;
            };
            let Ok(page_id) = pages.page_id(document, page_number) else {
                continue;
            };
            let probe = placed_image_geometry_probe(update);
            let expected_name = update.stable_key.as_deref().unwrap_or_default();
            let Ok(Some(stamp_ref)) =
                resolve_placed_image_target(document, page_id, &probe, expected_name)
            else {
                continue;
            };
            let Ok(stamp_dict) = document.dictionary(stamp_ref) else {
                continue;
            };
            if let Ok(graph) = discover_stamp_image_graph(document, stamp_dict) {
                form_ids.extend(graph.forms.iter().map(|form| form.id));
            }
        }
    }
    let mut seen = HashSet::new();
    let mut remaining = MAX_PLACED_IMAGE_AGGREGATE_BYTES as usize;
    for form_id in form_ids {
        if !seen.insert(form_id) {
            continue;
        }
        if remaining == 0 {
            return Err("Stamp appearance forms exceed the aggregate byte ceiling".into());
        }
        let limit = remaining.min(MAX_STAMP_APPEARANCE_STREAM_BYTES);
        if incremental
            .materialize_base_stream(streams, form_id, limit)
            .is_ok()
        {
            if let Ok(stream) = incremental
                .get_prev_documents()
                .get_object(form_id)
                .and_then(Object::as_stream)
            {
                remaining = remaining.saturating_sub(stream.content.len());
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_recovery_image(
    document: &impl PdfObjectSource,
    source: &PdfAnnotationParseStampImage,
) -> Result<ObjectId> {
    let image_ref = (
        u32::try_from(source.object_number)?,
        u16::try_from(source.generation_number)?,
    );
    let stream = document.object(image_ref)?.as_stream()?;
    let (byte_length, sha256) = placed_raster_source_identity(document, stream)?;
    if stream.dict.get(b"Subtype")?.as_name()? != b"Image"
        || byte_length != source.byte_length
        || sha256 != source.sha256
    {
        return Err("Placed image recovery source identity does not match".into());
    }
    Ok(image_ref)
}

#[allow(clippy::too_many_arguments)]
fn recreate_placed_image(
    document: &mut impl PdfObjectStore,
    update: &PlacedImageGeometryUpdate,
    probe: &PlacedImage,
    geometry: &PlacedImageGeometry,
    page_id: ObjectId,
    image_ref: ObjectId,
    modified_at: &str,
    identity_bindings: &mut Option<&mut Vec<AnnotationIdentityBinding>>,
) -> Result<ObjectId> {
    if update.annotation_id.is_some()
        || update
            .stable_key
            .as_deref()
            .is_none_or(|key| key.trim().is_empty())
    {
        return Err("Placed image recovery requires an unbound stable identity".into());
    }
    let appearance_ref = document.add_object(build_placed_image_appearance_stream(
        image_ref,
        geometry,
        &format!("Im{}", image_ref.0),
    ));
    let mut stamp =
        build_placed_image_stamp_dict(probe, geometry, appearance_ref, 0, 0, modified_at);
    stamp.set("P", Object::Reference(page_id));
    let stamp_ref = document.add_object(stamp);
    report_stamp_identity_binding(identity_bindings, probe, stamp_ref);
    Ok(stamp_ref)
}

pub(crate) fn apply_placed_image_geometry_updates(
    document: &mut impl PdfObjectStore,
    updates: &[PlacedImageGeometryUpdate],
    modified_at: &str,
    identity_bindings: &mut Option<&mut Vec<AnnotationIdentityBinding>>,
) -> Result<()> {
    let located = document.located_pages().cloned();
    let pages = PageLookup::new(document, located.as_ref())?;
    let mut edited = HashSet::new();
    for update in updates {
        let page_id = pages.page_id(document, mutation_page_number(update.page_index)?)?;
        edited.extend(resolve_placed_image_target(
            document,
            page_id,
            &placed_image_geometry_probe(update),
            update.stable_key.as_deref().unwrap_or_default(),
        )?);
    }
    let private_resources = PrivateStampResources::find(document, &edited);
    for update in updates {
        let page_number = update
            .page_index
            .checked_add(1)
            .ok_or("Invalid placed image page index")?;
        let page_id = pages.page_id(document, page_number)?;
        let page_view = resolve_page_view(document, page_id)?;
        let page_rotation = resolve_page_rotation(document, page_id)?;
        let probe = placed_image_geometry_probe(update);
        let expected_name = update.stable_key.as_deref().unwrap_or_default();
        let geometry = placed_image_geometry(&probe, page_view, page_rotation)?;
        let stamp_ref = match resolve_placed_image_target(document, page_id, &probe, expected_name)?
        {
            Some(reference) => reference,
            None => {
                let source = update
                    .source_image
                    .as_ref()
                    .ok_or("Placed image geometry target was not found")?;
                let image_ref = validate_recovery_image(document, source)?;
                let stamp_ref = recreate_placed_image(
                    document,
                    update,
                    &probe,
                    &geometry,
                    page_id,
                    image_ref,
                    modified_at,
                    identity_bindings,
                )?;
                let mut annots = get_page_annots(document, page_id)?;
                annots.push(Object::Reference(stamp_ref));
                document
                    .dictionary_mut(page_id)?
                    .set("Annots", Object::Array(annots));
                continue;
            }
        };
        let stamp_dict = document.dictionary(stamp_ref)?;
        if annotation_is_restricted(document, stamp_dict)? {
            return Err("Placed image target has visibility or edit restrictions".into());
        }
        let validated = validate_stamp_image_graph(document, stamp_dict, page_view, page_rotation)
            .map_err(|error| {
                format!("Placed image appearance cannot be safely rebuilt: {error}")
            })?;
        let (appearance_ref, image_ref) = (validated.appearance_id, validated.image_id);
        if let Some(source) = &update.source_image {
            if validate_recovery_image(document, source)? != image_ref {
                return Err("Placed image geometry source identity does not match".into());
            }
        }
        let appearance = build_placed_image_appearance_stream(
            image_ref,
            &geometry,
            &format!("Im{}", image_ref.0),
        );
        let appearance_ref = if private_resources
            .as_ref()
            .is_some_and(|private| private.contains(stamp_ref, appearance_ref))
        {
            document.put_object(appearance_ref, Object::Stream(appearance));
            appearance_ref
        } else {
            document.add_object(appearance)
        };
        let stamp = document.dictionary_mut(stamp_ref)?;
        patch_placed_image_stamp_dict(
            stamp,
            &geometry,
            appearance_ref,
            expected_name,
            modified_at,
            update.author.as_deref(),
        );
    }
    Ok(())
}

/// Report a newly created stamp's durable identity. A stamp carries its
/// stable key, or falls back to the pdf.js-era annotation id for imported
/// images; stamps with neither have no identity to report.
fn report_stamp_identity_binding(
    identity_bindings: &mut Option<&mut Vec<AnnotationIdentityBinding>>,
    image: &PlacedImage,
    stamp_ref: ObjectId,
) {
    append_annotation_identity_binding(
        identity_bindings,
        image.stable_key.as_deref(),
        image.annotation_id.as_deref(),
        stamp_ref,
    );
}
