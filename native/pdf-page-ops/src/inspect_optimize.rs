//! `inspect-pdf-optimize`: what a PDF's bytes are spent on, and how its
//! pages and images would respond to optimization, read without changing it.
//!
//! Every stream is counted once by its object, so an image or font that many
//! pages share adds its bytes once. Page content is walked by the same image
//! walk `recompress-images` uses and pages are classified by the same checks
//! `classify-page-images` runs. Walking stops at page and content budgets and
//! the stream inventory at a stream budget; a report cut short says so with
//! `isPartial`.

use super::*;
use serde::Serialize;

const INSPECT_PDF_OPTIMIZE_FORMAT: &str = "evb-pdf-inspect-optimize";
/// Pages walked and classified before the report is marked partial.
/// Desktop walks up to the document page-count ceiling so 20k+ page books are
/// not cut short halfway; WASM and Android keep the 10k-page bound.
const MAX_INSPECT_PAGES: u32 = if cfg!(any(target_family = "wasm", target_os = "android")) {
    10_000
} else {
    MAX_PATH_INPUT_PDF_PAGES as u32
};
/// Decoded content the image walk may read across the document.
const MAX_INSPECT_CONTENT_BYTES: usize = 256 * 1024 * 1024;
/// Streams inventoried before the byte breakdown is marked partial.
const MAX_INSPECT_STREAMS: usize = if cfg!(any(target_family = "wasm", target_os = "android")) {
    500_000
} else {
    2_000_000
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum OptimizePreset {
    Lossless,
    HighQuality,
    BalancedScanned,
    SmallScanned,
    BlackAndWhite,
    Custom,
}

impl BytesBreakdown {
    pub(crate) fn recommend(&self, pages: u32, images: u32, scans: u32) -> OptimizePreset {
        let image_bytes = self.jpeg_images
            + self.flate_or_raw_images
            + self.monochrome_images
            + self.other_images;
        let total = image_bytes + self.fonts + self.content_streams + self.thumbnails + self.other;
        if pages == 0
            || images == 0
            || image_bytes == 0
            || (image_bytes as f64) < total as f64 * 0.4
            || self.monochrome_images as f64 >= image_bytes as f64 * 0.5
        {
            OptimizePreset::Lossless
        } else if scans >= pages.div_ceil(2) {
            OptimizePreset::BalancedScanned
        } else {
            OptimizePreset::HighQuality
        }
    }
}

#[derive(Default, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
#[serde(rename_all = "camelCase")]
pub(crate) struct BytesBreakdown {
    jpeg_images: u64,
    flate_or_raw_images: u64,
    monochrome_images: u64,
    other_images: u64,
    fonts: u64,
    content_streams: u64,
    thumbnails: u64,
    other: u64,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct ImageSummary {
    image_count: u32,
    jpeg_count: u32,
    flate_or_raw_count: u32,
    monochrome_count: u32,
    min_dpi: Option<f64>,
    max_dpi: Option<f64>,
    median_dpi: Option<f64>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct PageSummary {
    scanned_eligible_pages: u32,
    mixed_pages: u32,
    vector_or_text_only_pages: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectPdfOptimizeReport {
    format: &'static str,
    page_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    recommended_preset: Option<OptimizePreset>,
    bytes_breakdown: BytesBreakdown,
    is_partial: bool,
    image_summary: ImageSummary,
    page_summary: PageSummary,
    /// Representative 1-based page for visual preview: the walked page carrying
    /// the largest total image bytes (falling back to page 1 when non-empty).
    sample_page_number: Option<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ImageKind {
    Jpeg,
    FlateOrRaw,
    Monochrome,
    Other,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StreamRole {
    Font,
    Content,
    Thumbnail,
}

pub(crate) fn inspect_pdf_optimize_from_source<S: ByteSource>(
    source: S,
    len: u64,
) -> Result<Vec<u8>> {
    let classify = |error| classify_pdf_load_error(error, "Failed to parse PDF structure");
    let mut pdf = SourcePdf::open_append_base(source, len).map_err(classify)?;
    let mut incremental = pdf.take_append_base().map_err(classify)?;
    let report = inspect_pdf_optimize_in(&mut incremental, &pdf, len, MAX_INSPECT_PAGES)?;
    Ok(serde_json::to_vec(&report)?)
}

fn resolved<'a>(document: &'a Document, object: &'a Object) -> Option<&'a Object> {
    document.dereference(object).ok().map(|(_, value)| value)
}

fn reference_ids(document: &Document, object: &Object, ids: &mut Vec<ObjectId>) {
    match object {
        Object::Reference(id) => {
            ids.push(*id);
            if let Ok(Object::Array(items)) = document.get_object(*id) {
                ids.extend(items.iter().filter_map(|item| item.as_reference().ok()));
            }
        }
        Object::Array(items) => {
            ids.extend(items.iter().filter_map(|item| item.as_reference().ok()))
        }
        _ => {}
    }
}

fn filter_names(document: &Document, dict: &Dictionary) -> Vec<Vec<u8>> {
    let Some(filters) = dict.get(b"Filter").ok().and_then(|f| resolved(document, f)) else {
        return Vec::new();
    };
    match filters {
        Object::Name(name) => vec![name.clone()],
        Object::Array(items) => items
            .iter()
            .filter_map(|item| resolved(document, item)?.as_name().ok().map(<[u8]>::to_vec))
            .collect(),
        _ => Vec::new(),
    }
}

fn image_kind(document: &Document, dict: &Dictionary) -> ImageKind {
    let filters = filter_names(document, dict);
    let has = |name: &[u8]| filters.iter().any(|filter| filter == name);
    let one_bit = dict
        .get(b"BitsPerComponent")
        .ok()
        .and_then(|bits| resolved(document, bits)?.as_i64().ok())
        == Some(1)
        || dict
            .get(b"ImageMask")
            .ok()
            .and_then(|mask| resolved(document, mask)?.as_bool().ok())
            .unwrap_or(false);
    if has(b"DCTDecode") {
        ImageKind::Jpeg
    } else if has(b"JPXDecode") {
        ImageKind::Other
    } else if has(b"JBIG2Decode") || has(b"CCITTFaxDecode") || one_bit {
        ImageKind::Monochrome
    } else {
        ImageKind::FlateOrRaw
    }
}

/// Which streams the document's dictionaries name as font programs, page
/// content and thumbnails, which images other images use as masks, and which
/// streams appear in any `/XObject` resource dictionary.
fn stream_roles(
    document: &Document,
) -> (
    HashMap<ObjectId, StreamRole>,
    HashSet<ObjectId>,
    HashSet<ObjectId>,
) {
    let mut roles = HashMap::new();
    let mut masks = HashSet::new();
    let mut xobjects = HashSet::new();
    let mut assign = |ids: Vec<ObjectId>, role: StreamRole| {
        for id in ids {
            roles.entry(id).or_insert(role);
        }
    };
    for object in document.objects.values() {
        let dict = match object {
            Object::Dictionary(dict) => dict,
            Object::Stream(stream) => &stream.dict,
            _ => continue,
        };
        let mut ids = Vec::new();
        for key in [b"FontFile".as_slice(), b"FontFile2", b"FontFile3"] {
            if let Ok(entry) = dict.get(key) {
                reference_ids(document, entry, &mut ids);
            }
        }
        if let Some(Object::Dictionary(procs)) = dict
            .get(b"CharProcs")
            .ok()
            .and_then(|procs| resolved(document, procs))
        {
            ids.extend(
                procs
                    .iter()
                    .filter_map(|(_, entry)| entry.as_reference().ok()),
            );
        }
        assign(std::mem::take(&mut ids), StreamRole::Font);
        if let Some(Object::Dictionary(xobj_dict)) = dict
            .get(b"XObject")
            .ok()
            .and_then(|xobj| resolved(document, xobj))
        {
            xobjects.extend(
                xobj_dict
                    .iter()
                    .filter_map(|(_, entry)| entry.as_reference().ok()),
            );
        }
        if dict.get(b"Type").and_then(Object::as_name).ok() == Some(b"Page") {
            if let Ok(contents) = dict.get(b"Contents") {
                reference_ids(document, contents, &mut ids);
                assign(std::mem::take(&mut ids), StreamRole::Content);
            }
            if let Ok(thumb) = dict.get(b"Thumb") {
                reference_ids(document, thumb, &mut ids);
                assign(std::mem::take(&mut ids), StreamRole::Thumbnail);
            }
        }
        if dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Image") {
            for key in [b"SMask".as_slice(), b"Mask"] {
                if let Ok(id) = dict.get(key).and_then(Object::as_reference) {
                    masks.insert(id);
                }
            }
        }
    }
    (roles, masks, xobjects)
}

fn rounded(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn inspect_pdf_optimize_in<S: ByteSource>(
    incremental: &mut IncrementalDocument,
    source: &SourcePdf<S>,
    source_len: u64,
    max_pages: u32,
) -> Result<InspectPdfOptimizeReport> {
    assert_plaintext_base(
        incremental.get_prev_documents(),
        "Encrypted PDFs are not supported by native page ops",
    )?;
    let structural = Some(source as StructuralSource);
    let resolver = PageTreeResolver::new(&incremental.previous_document)?;
    let page_count = resolver.page_count();
    let mut is_partial = false;
    let mut has_oversize_stream = false;

    // Inventory every stream once by object.
    let mut breakdown = BytesBreakdown::default();
    let mut summary = ImageSummary::default();
    let mut images = HashMap::new();
    {
        let document = &incremental.previous_document;
        let (roles, masks, xobjects) = stream_roles(document);
        let mut streams = 0usize;
        for (&id, object) in &document.objects {
            let Object::Stream(stream) = object else {
                continue;
            };
            streams += 1;
            if streams > MAX_INSPECT_STREAMS {
                is_partial = true;
                break;
            }
            let bytes = source
                .stream_range(id)
                .map_or(stream.content.len() as u64, |(_, _, len)| len);
            if bytes > MAX_ENCODED_PDF_BYTES as u64 {
                has_oversize_stream = true;
            }
            if roles.get(&id) == Some(&StreamRole::Thumbnail) && !xobjects.contains(&id) {
                breakdown.thumbnails += bytes;
                continue;
            }
            let is_image =
                stream.dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Image");
            if is_image {
                let kind = image_kind(document, &stream.dict);
                *match kind {
                    ImageKind::Jpeg => &mut breakdown.jpeg_images,
                    ImageKind::FlateOrRaw => &mut breakdown.flate_or_raw_images,
                    ImageKind::Monochrome => &mut breakdown.monochrome_images,
                    ImageKind::Other => &mut breakdown.other_images,
                } += bytes;
                if !masks.contains(&id) {
                    images.insert(id, bytes);
                    summary.image_count += 1;
                    match kind {
                        ImageKind::Jpeg => summary.jpeg_count += 1,
                        ImageKind::FlateOrRaw => summary.flate_or_raw_count += 1,
                        ImageKind::Monochrome => summary.monochrome_count += 1,
                        ImageKind::Other => {}
                    }
                }
                continue;
            }
            let is_form =
                stream.dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Form");
            *match roles.get(&id) {
                Some(StreamRole::Font) => &mut breakdown.fonts,
                Some(StreamRole::Thumbnail) => &mut breakdown.thumbnails,
                Some(StreamRole::Content) => &mut breakdown.content_streams,
                None if is_form => &mut breakdown.content_streams,
                None => &mut breakdown.other,
            } += bytes;
        }
    }

    // Walk page content for placements, within the page and content budgets.
    let walked_pages = page_count.min(max_pages);
    is_partial |= walked_pages < page_count;
    let mut walked = Vec::with_capacity(walked_pages as usize);
    let mut pages_with_images = HashSet::new();
    let mut page_image_bytes: HashMap<u32, u64> = HashMap::new();
    let mut dpis = Vec::new();
    {
        let mut walk = ImageWalk::new(&*incremental, structural, 1.0, MAX_PIN_TRAVERSAL_NODES);
        for page_number in 1..=walked_pages {
            if walk.content_bytes_read.get() > MAX_INSPECT_CONTENT_BYTES {
                is_partial = true;
                break;
            }
            let Ok(page_id) = resolver.page_id(&incremental.previous_document, page_number) else {
                is_partial = true;
                continue;
            };
            if walk.walk_page(page_number, page_id).is_err() {
                is_partial = true;
                continue;
            }
            walked.push((page_number, page_id));
        }
        for (id, usage) in &walk.uses {
            pages_with_images.extend(usage.pages.iter().copied());
            if let Some(&bytes) = images.get(id) {
                for &page_number in &usage.pages {
                    let total = page_image_bytes.entry(page_number).or_insert(0);
                    *total = total.saturating_add(bytes);
                }
                let dpi = 1.0 / usage.needed_scale;
                if dpi.is_finite() && dpi > 0.0 {
                    dpis.push(dpi);
                }
            }
        }
    }
    let sample_page_number = page_image_bytes
        .into_iter()
        .max_by(|(p1, b1), (p2, b2)| b1.cmp(b2).then_with(|| p2.cmp(p1)))
        .map(|(page, _)| page)
        .or((page_count > 0).then_some(1));
    dpis.sort_by(f64::total_cmp);
    summary.min_dpi = dpis.first().copied().map(rounded);
    summary.max_dpi = dpis.last().copied().map(rounded);
    summary.median_dpi = match dpis.len() {
        0 => None,
        len if len % 2 == 1 => Some(rounded(dpis[len / 2])),
        len => Some(rounded((dpis[len / 2 - 1] + dpis[len / 2]) / 2.0)),
    };

    // Classify the walked pages with the `classify-page-images` checks.
    let mut pages = PageSummary::default();
    for (page_number, page_id) in walked {
        let Ok(classification) =
            inspect_source_page_for_replacement(incremental, structural, page_id, false, true)
        else {
            is_partial = true;
            continue;
        };
        if classification.outcome.is_none() {
            pages.scanned_eligible_pages += 1;
        } else if pages_with_images.contains(&page_number)
            || !classification.painted.images.is_empty()
            || classification.painted.inline_image
        {
            pages.mixed_pages += 1;
        } else {
            pages.vector_or_text_only_pages += 1;
        }
    }

    let recommended_preset = if source_len > MAX_ENCODED_PDF_BYTES as u64 {
        #[cfg(target_family = "wasm")]
        {
            let _ = has_oversize_stream;
            None
        }
        #[cfg(not(target_family = "wasm"))]
        {
            (!has_oversize_stream).then(|| {
                breakdown.recommend(
                    page_count,
                    summary.image_count,
                    pages.scanned_eligible_pages,
                )
            })
        }
    } else {
        Some(breakdown.recommend(
            page_count,
            summary.image_count,
            pages.scanned_eligible_pages,
        ))
    };

    Ok(InspectPdfOptimizeReport {
        format: INSPECT_PDF_OPTIMIZE_FORMAT,
        page_count,
        recommended_preset,
        bytes_breakdown: breakdown,
        is_partial,
        image_summary: summary,
        page_summary: pages,
        sample_page_number,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg_image(width: u32, height: u32) -> Stream {
        let mut data = Vec::new();
        jpeg_encoder::Encoder::new(&mut data, 80)
            .encode(
                &vec![100u8; (width * height) as usize],
                width as u16,
                height as u16,
                jpeg_encoder::ColorType::Luma,
            )
            .unwrap();
        let mut stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => i64::from(width),
                "Height" => i64::from(height),
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
                "ColorSpace" => "DeviceGray",
            },
            data,
        );
        stream.allows_compression = false;
        stream
    }

    fn raw_stream(dict: Dictionary, bytes: Vec<u8>) -> Stream {
        let mut stream = Stream::new(dict, bytes);
        stream.allows_compression = false;
        stream
    }

    struct Fixture {
        bytes: Vec<u8>,
        jpeg_bytes: u64,
        content_bytes: u64,
    }

    /// Four pages: an image scan at 300 DPI, the same image at 150 DPI under
    /// visible text, text alone with a thumbnail, and a second image scan at
    /// 200 DPI. A font program is embedded once.
    fn fixture() -> Fixture {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let image_a = jpeg_image(300, 300);
        let image_b = jpeg_image(200, 200);
        let jpeg_bytes = (image_a.content.len() + image_b.content.len()) as u64;
        let image_a = document.add_object(image_a);
        let image_b = document.add_object(image_b);
        let font_file = document.add_object(raw_stream(dictionary! {}, vec![7u8; 100]));
        let descriptor = document.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "Embedded",
            "FontFile2" => font_file,
        });
        let font = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "TrueType",
            "BaseFont" => "Embedded",
            "FontDescriptor" => descriptor,
        });
        let thumb = document.add_object(raw_stream(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 5,
                "Height" => 10,
                "BitsPerComponent" => 8,
                "ColorSpace" => "DeviceGray",
                "Filter" => "FlateDecode",
            },
            vec![1u8; 50],
        ));
        let specs: [(f64, &str, Option<ObjectId>); 4] = [
            (72.0, "q 72 0 0 72 0 0 cm /A Do Q", None),
            (
                144.0,
                "q 144 0 0 144 0 0 cm /A Do Q BT /F1 12 Tf 10 10 Td (Hi) Tj ET",
                None,
            ),
            (72.0, "BT /F1 12 Tf 10 10 Td (Text) Tj ET", Some(thumb)),
            (72.0, "q 72 0 0 72 0 0 cm /B Do Q", None),
        ];
        let mut kids = Vec::new();
        let mut content_bytes = 0;
        for (size, content, thumb) in specs {
            content_bytes += content.len() as u64;
            let contents =
                document.add_object(raw_stream(dictionary! {}, content.as_bytes().to_vec()));
            let mut page = dictionary! {
                "Type" => "Page",
                "Parent" => pages,
                "MediaBox" => vec![0.into(), 0.into(), size.into(), size.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "A" => image_a, "B" => image_b },
                    "Font" => dictionary! { "F1" => font },
                },
                "Contents" => contents,
            };
            if let Some(thumb) = thumb {
                page.set("Thumb", thumb);
            }
            kids.push(Object::Reference(document.add_object(page)));
        }
        document.set_object(
            pages,
            dictionary! { "Type" => "Pages", "Count" => 4, "Kids" => kids },
        );
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        document.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        Fixture {
            bytes,
            jpeg_bytes,
            content_bytes,
        }
    }

    #[test]
    fn counts_shared_streams_once_and_summarizes_images_and_pages() {
        let fixture = fixture();
        let report: serde_json::Value = serde_json::from_slice(
            &inspect_pdf_optimize_from_source(&fixture.bytes[..], fixture.bytes.len() as u64)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(report["format"], INSPECT_PDF_OPTIMIZE_FORMAT);
        assert_eq!(report["pageCount"], 4);
        assert_eq!(report["isPartial"], false);
        let bytes = &report["bytesBreakdown"];
        // Image A is drawn on two pages and counted once.
        assert_eq!(bytes["jpegImages"], fixture.jpeg_bytes);
        assert_eq!(bytes["flateOrRawImages"], 0);
        assert_eq!(bytes["monochromeImages"], 0);
        assert_eq!(bytes["otherImages"], 0);
        assert_eq!(bytes["fonts"], 100);
        assert_eq!(bytes["thumbnails"], 50);
        assert_eq!(bytes["contentStreams"], fixture.content_bytes);
        assert_eq!(bytes["other"], 0);

        let images = &report["imageSummary"];
        assert_eq!(images["imageCount"], 2);
        assert_eq!(images["jpegCount"], 2);
        assert_eq!(images["flateOrRawCount"], 0);
        assert_eq!(images["monochromeCount"], 0);
        // Image A's resolution is its lowest placement's: 150 DPI.
        assert_eq!(images["minDpi"], 150.0);
        assert_eq!(images["maxDpi"], 200.0);
        assert_eq!(images["medianDpi"], 175.0);

        let pages = &report["pageSummary"];
        assert_eq!(pages["scannedEligiblePages"], 2);
        assert_eq!(pages["mixedPages"], 1);
        assert_eq!(pages["vectorOrTextOnlyPages"], 1);
        // Page 1 and page 2 share the larger image A; tie-breaks to lowest page number.
        assert_eq!(report["samplePageNumber"], 1);
    }

    #[test]
    fn sample_page_number_picks_page_with_largest_image_bytes() {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let small = document.add_object(jpeg_image(32, 32));
        // Textured image compresses larger than flat gray.
        let mut noisy_pixels = Vec::with_capacity(256 * 256);
        for y in 0..256u32 {
            for x in 0..256u32 {
                noisy_pixels.push(((x * 37 + y * 91 + (x ^ y) * 13) % 256) as u8);
            }
        }
        let mut large_jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut large_jpeg, 90)
            .encode(&noisy_pixels, 256, 256, jpeg_encoder::ColorType::Luma)
            .unwrap();
        let mut large_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 256,
                "Height" => 256,
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
                "ColorSpace" => "DeviceGray",
            },
            large_jpeg,
        );
        large_stream.allows_compression = false;
        let large = document.add_object(large_stream);

        let mut kids = Vec::new();
        for (name, img) in [("Small", small), ("Large", large)] {
            let contents = document.add_object(raw_stream(
                dictionary! {},
                format!("q 200 0 0 200 0 0 cm /{name} Do Q").into_bytes(),
            ));
            let page = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
                "Resources" => dictionary! { "XObject" => dictionary! { name => img } },
                "Contents" => contents,
            });
            kids.push(Object::Reference(page));
        }
        document.set_object(
            pages,
            dictionary! { "Type" => "Pages", "Count" => 2, "Kids" => kids },
        );
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        document.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();

        let report: serde_json::Value = serde_json::from_slice(
            &inspect_pdf_optimize_from_source(&bytes[..], bytes.len() as u64).unwrap(),
        )
        .unwrap();
        assert_eq!(report["samplePageNumber"], 2);
    }

    #[test]
    fn a_page_budget_marks_the_report_partial() {
        let fixture = fixture();
        let len = fixture.bytes.len() as u64;
        let mut pdf = SourcePdf::open_append_base(&fixture.bytes[..], len).unwrap();
        let mut incremental = pdf.take_append_base().unwrap();
        let report = inspect_pdf_optimize_in(&mut incremental, &pdf, len, 2).unwrap();
        assert!(report.is_partial);
        assert_eq!(report.page_count, 4);
        assert_eq!(report.page_summary.scanned_eligible_pages, 1);
        assert_eq!(report.page_summary.mixed_pages, 1);
        assert_eq!(report.page_summary.vector_or_text_only_pages, 0);
        // The stream inventory still covers the whole document.
        assert_eq!(report.bytes_breakdown.jpeg_images, fixture.jpeg_bytes);
        assert_eq!(report.image_summary.min_dpi, Some(150.0));
        assert_eq!(report.image_summary.max_dpi, Some(150.0));
    }

    #[test]
    fn malformed_input_fails_instead_of_reporting() {
        assert!(inspect_pdf_optimize_from_source(&b"not a pdf"[..], 9).is_err());
    }

    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    #[test]
    fn desktop_inspect_limits_do_not_truncate_20k_page_documents() {
        const {
            assert!(MAX_INSPECT_PAGES >= 20_000);
            assert!(MAX_INSPECT_STREAMS >= 1_000_000);
        }
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn large_scanned_pdf_above_512_mib_recommends_scanned_preset_on_desktop() {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let img = document.add_object(jpeg_image(400, 500));
        let contents = document.add_object(raw_stream(
            dictionary! {},
            b"q 96 0 0 120 0 0 cm /A Do Q".to_vec(),
        ));
        let page = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 96.into(), 120.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "A" => img } },
            "Contents" => contents,
        });
        document.set_object(
            pages,
            dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![Object::Reference(page)] },
        );
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        document.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();

        let xref_pos = bytes
            .windows(5)
            .rposition(|window| window == b"xref\n")
            .unwrap();
        let startxref_pos = bytes
            .windows(10)
            .rposition(|window| window == b"startxref\n")
            .unwrap();
        let pad_len = MAX_ENCODED_PDF_BYTES as u64 + 1024 * 1024;
        let new_xref_offset = xref_pos as u64 + pad_len;
        let prefix = bytes[..xref_pos].to_vec();
        let mut suffix = bytes[xref_pos..startxref_pos].to_vec();
        suffix.extend_from_slice(format!("startxref\n{new_xref_offset}\n%%EOF\n").as_bytes());

        struct VirtualPaddedPdf {
            prefix: Vec<u8>,
            pad_len: u64,
            suffix: Vec<u8>,
        }
        impl ByteSource for VirtualPaddedPdf {
            fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
                let prefix_len = self.prefix.len() as u64;
                let suffix_start = prefix_len + self.pad_len;
                let total = suffix_start + self.suffix.len() as u64;
                if offset
                    .checked_add(buffer.len() as u64)
                    .is_none_or(|end| end > total)
                {
                    return Err(std::io::ErrorKind::UnexpectedEof.into());
                }
                for (i, slot) in buffer.iter_mut().enumerate() {
                    let pos = offset + i as u64;
                    *slot = if pos < prefix_len {
                        self.prefix[pos as usize]
                    } else if pos < suffix_start {
                        b' '
                    } else {
                        self.suffix[(pos - suffix_start) as usize]
                    };
                }
                Ok(())
            }

            fn copy_range(
                &self,
                mut offset: u64,
                mut len: u64,
                output: &mut impl std::io::Write,
            ) -> std::io::Result<()> {
                let mut buf = [0u8; 64 * 1024];
                while len > 0 {
                    let take = len.min(buf.len() as u64) as usize;
                    self.read_at(offset, &mut buf[..take])?;
                    output.write_all(&buf[..take])?;
                    offset += take as u64;
                    len -= take as u64;
                }
                Ok(())
            }
        }

        let virtual_pdf = VirtualPaddedPdf {
            prefix,
            pad_len,
            suffix,
        };
        let virtual_len =
            virtual_pdf.prefix.len() as u64 + virtual_pdf.pad_len + virtual_pdf.suffix.len() as u64;
        assert!(virtual_len > MAX_ENCODED_PDF_BYTES as u64);

        let report: serde_json::Value = serde_json::from_slice(
            &inspect_pdf_optimize_from_source(virtual_pdf, virtual_len).unwrap(),
        )
        .unwrap();
        assert_eq!(report["pageCount"], 1);
        assert_eq!(report["pageSummary"]["scannedEligiblePages"], 1);
        assert_eq!(report["recommendedPreset"], "balancedScanned");
    }
}
