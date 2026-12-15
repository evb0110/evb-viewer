//! Host-file streaming ABI for `evb-pdf-image-combine`.
//!
//! Compiled into the one shipped Wasm artifact (`wasm-host-io`), beside the
//! in-memory entry points, which call no host import.
//! Inputs are opened lazily by source index on the host (which enforces
//! regular-file and same-file/hard-link alias checks), read positionally
//! using 64-bit offsets, and streamed to a staged host output sink without
//! buffering the whole PDF in Wasm linear memory.

use evb_native_support::{NativeError, NativeErrorCode};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
};

use crate::{
    compact_manifest_line::parse_compact_manifest_line_with,
    effective_max_output_bytes, encode_netpbm_reader_as_jpeg, encode_netpbm_reader_as_png_with_dpi,
    map_output_limit_error,
    netpbm::probe_netpbm_reader,
    pdf::{
        AffineMaskedLayeredPdfPage, BilevelPayload, BilevelStream, ImagePage, ImagePayload,
        LayeredImagePayload, LayeredPdfImage, LayeredPdfPage, MaskPdfPage, PdfImagePlacement,
        PdfPageSize, PdfWriter, SoftLayeredPdfPage, SoftMaskStream, SparseZeroFillWrite,
    },
    prepare_host_page_spec,
    tiff_io::{combine_tiff_host_specs, combine_tiff_host_specs_with_first_page_meta},
    validate_image_page_width_points, write_counted_page, write_pdf_host_specs, FramePolicy,
    HostCombineSummary, HostInputOpener, HostInputRef, HostSparseFillerPlan, ImageCompression,
    ImageProcessing, ImageSpec, OutputLimitWriter, PageSpec, PdfBilevelDecode, PdfBuildOptions,
    PipelineMetrics, PreparedPage, Result, DEFAULT_MAX_BILEVEL_PIXELS,
};

#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
pub(crate) const HOST_ABI_VERSION: u32 = 1;
const MAX_SAFE_HOST_OFFSET: u64 = (1u64 << 53) - 1;
const MAX_SOURCE_RANGE_PROBE_BYTES: usize = 64 * 1024 * 1024;
const PREPARED_PAGE_MAGIC: &[u8; 8] = b"EVBPP01\0";
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
const HOST_ERR_IO: i32 = -1;
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
const HOST_ERR_TOO_LARGE: i32 = -2;
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
const HOST_ERR_NATIVE_FAILURE: i32 = -3;
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
const HOST_ERR_INVALID_REQUEST: i32 = -4;
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
const HOST_ERR_CANCELLED: i32 = -5;

fn default_max_bilevel_pixels() -> u64 {
    DEFAULT_MAX_BILEVEL_PIXELS
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize, ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HostCombineRequest {
    pub(crate) operation: HostOperation,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize, ts_rs::TS))]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum HostOperation {
    BuildPdf(HostBuildPdfRequest),
    CombineTiff(HostCombineTiffRequest),
    ConvertImage(HostConvertImageRequest),
    #[serde(rename_all = "camelCase")]
    ProbeNetpbm {
        source_index: u32,
        max_pixels: u64,
    },
    PreparePage(HostPreparePageRequest),
    PdfSessionBegin(
        #[cfg_attr(not(target_family = "wasm"), allow(dead_code))] HostPdfSessionBeginRequest,
    ),
    PdfSessionFinish,
    PdfSessionAbort,
    #[serde(rename_all = "camelCase")]
    ReadSourceRange {
        source_index: u32,
        offset: u64,
        len: u64,
    },
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize, ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HostCombineTiffRequest {
    pub(crate) items: Vec<HostTiffItem>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) dpi: Option<u32>,
    pub(crate) max_pages: u64,
    pub(crate) max_pixels: u64,
    pub(crate) max_open_input_fds: u64,
    pub(crate) max_in_flight_bytes: u64,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) max_exclusive_page_bytes: Option<u64>,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize, ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HostTiffItem {
    pub(crate) source_index: u32,
    pub(crate) file_name: String,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(Serialize, ts_rs::TS))]
#[serde(rename_all = "kebab-case")]
pub(crate) enum HostConvertFormat {
    Png,
    Jpeg,
    TiffSingle,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize, ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HostConvertImageRequest {
    pub(crate) format: HostConvertFormat,
    pub(crate) source_index: u32,
    pub(crate) file_name: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) dpi: Option<u32>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) jpeg_quality: Option<u8>,
    pub(crate) max_pixels: u64,
    pub(crate) max_open_input_fds: u64,
    pub(crate) max_in_flight_bytes: u64,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) max_exclusive_page_bytes: Option<u64>,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize, ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HostPreparePageRequest {
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) default_dpi: Option<u32>,
    pub(crate) max_pixels: u64,
    #[serde(default = "default_max_bilevel_pixels")]
    #[cfg_attr(test, ts(as = "Option<_>", optional))]
    pub(crate) max_bilevel_pixels: u64,
    pub(crate) max_input_bytes: u64,
    pub(crate) max_tiff_frames: u64,
    pub(crate) max_open_input_fds: u64,
    pub(crate) max_in_flight_bytes: u64,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) max_exclusive_page_bytes: Option<u64>,
    pub(crate) spec: HostSinglePageSpec,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize, ts_rs::TS))]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum HostSinglePageSpec {
    Image {
        item: HostImageItem,
    },
    #[serde(rename_all = "camelCase")]
    CompactLine {
        line_number: usize,
        page_number: usize,
        sources: Vec<HostNamedSource>,
        line: String,
    },
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize, ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HostPdfSessionBeginRequest {
    pub(crate) total_specs: u64,
    pub(crate) max_pages: u64,
    pub(crate) max_output_bytes: u64,
    pub(crate) allow_large_output: bool,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) provenance_stamp_hex: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) image_page_width_points: Option<f64>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) sparse_filler: Option<HostSparseFiller>,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize, ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HostBuildPdfRequest {
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) default_dpi: Option<u32>,
    pub(crate) max_pages: u64,
    pub(crate) max_pixels: u64,
    #[serde(default = "default_max_bilevel_pixels")]
    #[cfg_attr(test, ts(as = "Option<_>", optional))]
    pub(crate) max_bilevel_pixels: u64,
    pub(crate) max_output_bytes: u64,
    pub(crate) allow_large_output: bool,
    pub(crate) max_input_bytes: u64,
    pub(crate) max_tiff_frames: u64,
    pub(crate) max_open_input_fds: u64,
    pub(crate) max_in_flight_bytes: u64,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) max_exclusive_page_bytes: Option<u64>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) provenance_stamp_hex: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) image_page_width_points: Option<f64>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) sparse_filler: Option<HostSparseFiller>,
    pub(crate) mode: HostPagesMode,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize, ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HostSparseFiller {
    pub(crate) after_page_specs: u64,
    pub(crate) byte_length: u64,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize, ts_rs::TS))]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum HostPagesMode {
    Images {
        items: Vec<HostImageItem>,
    },
    CompactManifest {
        sources: Vec<HostNamedSource>,
        lines: Vec<String>,
    },
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize, ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HostImageItem {
    pub(crate) source_index: u32,
    pub(crate) file_name: String,
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<_>", optional))]
    pub(crate) rotation_degrees: u16,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize, ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HostNamedSource {
    pub(crate) key: String,
    pub(crate) source_index: u32,
    pub(crate) file_name: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct HostBuildPdfResponse {
    pub(crate) page_count: usize,
    pub(crate) processed_specs: usize,
    pub(crate) bytes_written: u64,
    pub(crate) peak_open_fds: usize,
    pub(crate) peak_in_flight_bytes: u64,
    pub(crate) exclusive_admissions: usize,
}

impl From<HostCombineSummary> for HostBuildPdfResponse {
    fn from(summary: HostCombineSummary) -> Self {
        Self {
            page_count: summary.page_count,
            processed_specs: summary.processed_specs,
            bytes_written: summary.bytes_written,
            peak_open_fds: summary.metrics.peak_open_fds,
            peak_in_flight_bytes: summary.metrics.peak_in_flight_bytes,
            exclusive_admissions: summary.metrics.exclusive_admissions,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct HostConvertImageResponse {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) channels: u8,
    pub(crate) bytes_written: u64,
}

fn parse_host_request(bytes: &[u8]) -> Result<HostCombineRequest> {
    serde_json::from_slice(bytes).map_err(|error| {
        Box::new(NativeError::new(
            NativeErrorCode::InvalidRequest,
            format!("Invalid image-combine host WASM request JSON: {error}"),
        )) as Box<dyn std::error::Error>
    })
}

fn build_host_page_specs(request: &HostBuildPdfRequest) -> Result<Vec<PageSpec<HostInputRef>>> {
    if request.max_pages == 0 {
        return Err(Box::new(NativeError::new(
            NativeErrorCode::InvalidRequest,
            "maxPages must be at least 1",
        )));
    }
    if request.max_pixels == 0 || request.max_bilevel_pixels == 0 {
        return Err(Box::new(NativeError::new(
            NativeErrorCode::InvalidRequest,
            "Pixel limits must be positive",
        )));
    }
    if request.max_input_bytes == 0 {
        return Err(Box::new(NativeError::new(
            NativeErrorCode::InvalidRequest,
            "maxInputBytes must be positive",
        )));
    }
    if request.max_open_input_fds == 0 || request.max_in_flight_bytes == 0 {
        return Err(Box::new(NativeError::new(
            NativeErrorCode::InvalidRequest,
            "Pipeline admission limits must be positive",
        )));
    }

    match &request.mode {
        HostPagesMode::Images { items } => {
            if items.is_empty() {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::InvalidRequest,
                    "At least one image input is required",
                )));
            }
            if (items.len() as u64) > request.max_pages {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::TooLarge,
                    format!(
                        "Image input list exceeds the {}-page admission ceiling",
                        request.max_pages
                    ),
                )));
            }
            let mut specs = Vec::with_capacity(items.len());
            for item in items {
                if !matches!(
                    item.rotation_degrees,
                    0 | 90 | 180 | 270 | 360 | 450 | 540 | 630
                ) {
                    return Err(Box::new(NativeError::new(
                        NativeErrorCode::InvalidRequest,
                        format!("Invalid image rotation_degrees: {}", item.rotation_degrees),
                    )));
                }
                specs.push(PageSpec::Image {
                    page_size: None,
                    placement: None,
                    rotation_degrees: item.rotation_degrees,
                    image: ImageSpec {
                        source: HostInputRef {
                            source_index: item.source_index,
                            file_name: item.file_name.clone(),
                        },
                        compression: ImageCompression::Auto,
                        processing: ImageProcessing::None,
                        size_guardrail: None,
                    },
                    frames: FramePolicy::All,
                });
            }
            Ok(specs)
        }
        HostPagesMode::CompactManifest { sources, lines } => {
            if lines.is_empty() {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::InvalidRequest,
                    "At least one compact manifest line is required",
                )));
            }
            if (lines.len() as u64) > request.max_pages {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::TooLarge,
                    format!(
                        "Compact image manifest exceeds the {}-page admission ceiling",
                        request.max_pages
                    ),
                )));
            }
            let mut by_key = HashMap::with_capacity(sources.len());
            for source in sources {
                if by_key
                    .insert(
                        source.key.as_str(),
                        HostInputRef {
                            source_index: source.source_index,
                            file_name: source.file_name.clone(),
                        },
                    )
                    .is_some()
                {
                    return Err(Box::new(NativeError::new(
                        NativeErrorCode::InvalidRequest,
                        format!("Duplicate image-combine host source key: {}", source.key),
                    )));
                }
            }
            let resolve = |key: &str, line_number: usize| -> Result<HostInputRef> {
                by_key.get(key).cloned().ok_or_else(|| {
                    Box::new(NativeError::new(
                        NativeErrorCode::InvalidRequest,
                        format!("Compact manifest line {line_number} names no host source: {key}"),
                    )) as Box<dyn std::error::Error>
                })
            };
            let mut specs = Vec::with_capacity(lines.len());
            for (index, line) in lines.iter().enumerate() {
                specs.push(parse_compact_manifest_line_with(
                    line,
                    index + 1,
                    index + 1,
                    &resolve,
                )?);
            }
            Ok(specs)
        }
    }
}

fn build_single_host_page_spec(spec: &HostSinglePageSpec) -> Result<PageSpec<HostInputRef>> {
    match spec {
        HostSinglePageSpec::Image { item } => {
            if !matches!(
                item.rotation_degrees,
                0 | 90 | 180 | 270 | 360 | 450 | 540 | 630
            ) {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::InvalidRequest,
                    format!("Invalid image rotation_degrees: {}", item.rotation_degrees),
                )));
            }
            Ok(PageSpec::Image {
                page_size: None,
                placement: None,
                rotation_degrees: item.rotation_degrees,
                image: ImageSpec {
                    source: HostInputRef {
                        source_index: item.source_index,
                        file_name: item.file_name.clone(),
                    },
                    compression: ImageCompression::Auto,
                    processing: ImageProcessing::None,
                    size_guardrail: None,
                },
                frames: FramePolicy::All,
            })
        }
        HostSinglePageSpec::CompactLine {
            line_number,
            page_number,
            sources,
            line,
        } => {
            let mut by_key = HashMap::with_capacity(sources.len());
            for source in sources {
                if by_key
                    .insert(
                        source.key.as_str(),
                        HostInputRef {
                            source_index: source.source_index,
                            file_name: source.file_name.clone(),
                        },
                    )
                    .is_some()
                {
                    return Err(Box::new(NativeError::new(
                        NativeErrorCode::InvalidRequest,
                        format!("Duplicate image-combine host source key: {}", source.key),
                    )));
                }
            }
            let resolve = |key: &str, line_num: usize| -> Result<HostInputRef> {
                by_key.get(key).cloned().ok_or_else(|| {
                    Box::new(NativeError::new(
                        NativeErrorCode::InvalidRequest,
                        format!("Compact manifest line {line_num} names no host source: {key}"),
                    )) as Box<dyn std::error::Error>
                })
            };
            parse_compact_manifest_line_with(line, *line_number, *page_number, &resolve)
        }
    }
}

fn color_space_to_tag(color_space: &str) -> Result<u8> {
    match color_space {
        "DeviceGray" => Ok(1),
        "DeviceRGB" => Ok(2),
        "DeviceCMYK" => Ok(3),
        other => Err(Box::new(NativeError::new(
            NativeErrorCode::NativeFailure,
            format!("Unsupported prepared page color space: {other}"),
        ))),
    }
}

fn tag_to_color_space(tag: u8) -> Result<&'static str> {
    match tag {
        1 => Ok("DeviceGray"),
        2 => Ok("DeviceRGB"),
        3 => Ok("DeviceCMYK"),
        other => Err(Box::new(NativeError::new(
            NativeErrorCode::InvalidRequest,
            format!("Invalid prepared page color space tag: {other}"),
        ))),
    }
}

struct BinWriter {
    buf: Vec<u8>,
}

impl BinWriter {
    fn new(capacity: usize) -> Self {
        Self {
            buf: Vec::with_capacity(capacity),
        }
    }

    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn f64(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn bytes(&mut self, data: &[u8]) -> Result<()> {
        let len = u32::try_from(data.len()).map_err(|_| {
            NativeError::new(
                NativeErrorCode::TooLarge,
                "Prepared page payload exceeds 4 GiB wire limit",
            )
        })?;
        self.u32(len);
        self.buf.extend_from_slice(data);
        Ok(())
    }

    fn page_size(&mut self, size: &PdfPageSize) {
        self.f64(size.width_points);
        self.f64(size.height_points);
    }

    fn placement(&mut self, placement: &PdfImagePlacement) {
        self.f64(placement.x_points);
        self.f64(placement.y_points);
        self.f64(placement.width_points);
        self.f64(placement.height_points);
    }

    fn bilevel(&mut self, stream: &BilevelStream) -> Result<()> {
        self.u32(stream.width);
        self.u32(stream.height);
        match &stream.payload {
            BilevelPayload::PdfJbig2 { data, decode } => {
                self.u8(1);
                self.u8(match decode {
                    PdfBilevelDecode::Default => 0,
                    PdfBilevelDecode::Inverted => 1,
                });
                self.bytes(data)?;
            }
            BilevelPayload::Jbig2(data) => {
                self.u8(2);
                self.bytes(data)?;
            }
            BilevelPayload::CcittG4(data) => {
                self.u8(3);
                self.bytes(data)?;
            }
            BilevelPayload::Flate(data) => {
                self.u8(4);
                self.bytes(data)?;
            }
        }
        Ok(())
    }

    fn layered_image(&mut self, image: &LayeredPdfImage) -> Result<()> {
        self.u32(image.width);
        self.u32(image.height);
        self.u8(color_space_to_tag(image.color_space)?);
        match &image.payload {
            LayeredImagePayload::RawFlate {
                data,
                decode_params,
            } => {
                self.u8(1);
                self.bytes(decode_params.as_bytes())?;
                self.bytes(data)?;
            }
            LayeredImagePayload::Jpeg { data } => {
                self.u8(2);
                self.bytes(data)?;
            }
            LayeredImagePayload::Jpx { data } => {
                self.u8(3);
                self.bytes(data)?;
            }
        }
        Ok(())
    }

    fn opt_rgb(&mut self, color: Option<[u8; 3]>) {
        match color {
            Some([r, g, b]) => {
                self.u8(1);
                self.u8(r);
                self.u8(g);
                self.u8(b);
            }
            None => self.u8(0),
        }
    }
}

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(len).ok_or_else(|| {
            NativeError::new(
                NativeErrorCode::InvalidRequest,
                "Prepared page payload length overflow",
            )
        })?;
        let slice = self.data.get(self.pos..end).ok_or_else(|| {
            NativeError::new(
                NativeErrorCode::InvalidRequest,
                "Truncated prepared page payload",
            )
        })?;
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        let bytes: [u8; 2] = self.take(2)?.try_into().unwrap();
        Ok(u16::from_le_bytes(bytes))
    }

    fn u32(&mut self) -> Result<u32> {
        let bytes: [u8; 4] = self.take(4)?.try_into().unwrap();
        Ok(u32::from_le_bytes(bytes))
    }

    fn u64(&mut self) -> Result<u64> {
        let bytes: [u8; 8] = self.take(8)?.try_into().unwrap();
        Ok(u64::from_le_bytes(bytes))
    }

    fn f64(&mut self) -> Result<f64> {
        let bytes: [u8; 8] = self.take(8)?.try_into().unwrap();
        Ok(f64::from_le_bytes(bytes))
    }

    fn bytes_slice(&mut self) -> Result<&'a [u8]> {
        let len = usize::try_from(self.u32()?).map_err(|_| {
            NativeError::new(
                NativeErrorCode::TooLarge,
                "Prepared page field exceeds address space",
            )
        })?;
        self.take(len)
    }

    fn str_slice(&mut self) -> Result<&'a str> {
        let bytes = self.bytes_slice()?;
        std::str::from_utf8(bytes).map_err(|error| {
            Box::new(NativeError::new(
                NativeErrorCode::InvalidRequest,
                format!("Invalid UTF-8 in prepared page payload: {error}"),
            )) as Box<dyn std::error::Error>
        })
    }

    fn page_size(&mut self) -> Result<PdfPageSize> {
        Ok(PdfPageSize {
            width_points: self.f64()?,
            height_points: self.f64()?,
        })
    }

    fn placement(&mut self) -> Result<PdfImagePlacement> {
        Ok(PdfImagePlacement {
            x_points: self.f64()?,
            y_points: self.f64()?,
            width_points: self.f64()?,
            height_points: self.f64()?,
        })
    }

    fn bilevel_ref(&mut self) -> Result<BilevelStreamRef<'a>> {
        let width = self.u32()?;
        let height = self.u32()?;
        let payload = match self.u8()? {
            1 => {
                let decode = match self.u8()? {
                    0 => PdfBilevelDecode::Default,
                    1 => PdfBilevelDecode::Inverted,
                    other => {
                        return Err(Box::new(NativeError::new(
                            NativeErrorCode::InvalidRequest,
                            format!("Invalid PdfBilevelDecode tag: {other}"),
                        )))
                    }
                };
                BilevelPayloadRef::PdfJbig2 {
                    data: self.bytes_slice()?,
                    decode,
                }
            }
            2 => BilevelPayloadRef::Jbig2(self.bytes_slice()?),
            3 => BilevelPayloadRef::CcittG4(self.bytes_slice()?),
            4 => BilevelPayloadRef::Flate(self.bytes_slice()?),
            other => {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::InvalidRequest,
                    format!("Invalid BilevelPayload tag: {other}"),
                )))
            }
        };
        Ok(BilevelStreamRef {
            width,
            height,
            payload,
        })
    }

    fn layered_image_ref(&mut self) -> Result<LayeredPdfImageRef<'a>> {
        let width = self.u32()?;
        let height = self.u32()?;
        let color_space = tag_to_color_space(self.u8()?)?;
        let payload = match self.u8()? {
            1 => {
                let decode_params = self.str_slice()?;
                let data = self.bytes_slice()?;
                LayeredImagePayloadRef::RawFlate {
                    data,
                    decode_params,
                }
            }
            2 => LayeredImagePayloadRef::Jpeg {
                data: self.bytes_slice()?,
            },
            3 => LayeredImagePayloadRef::Jpx {
                data: self.bytes_slice()?,
            },
            other => {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::InvalidRequest,
                    format!("Invalid LayeredImagePayload tag: {other}"),
                )))
            }
        };
        Ok(LayeredPdfImageRef {
            width,
            height,
            color_space,
            payload,
        })
    }

    fn opt_rgb(&mut self) -> Result<Option<[u8; 3]>> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some([self.u8()?, self.u8()?, self.u8()?])),
            other => Err(Box::new(NativeError::new(
                NativeErrorCode::InvalidRequest,
                format!("Invalid optional RGB tag: {other}"),
            ))),
        }
    }
}

pub(crate) fn encode_prepared_page_batch(
    pages: &[PreparedPage],
    metrics: PipelineMetrics,
) -> Result<Vec<u8>> {
    let estimated_payload: usize = pages
        .iter()
        .map(|p| usize::try_from(p.payload_bytes()).unwrap_or(0))
        .fold(64usize, usize::saturating_add);
    let mut writer = BinWriter::new(estimated_payload);
    writer.buf.extend_from_slice(PREPARED_PAGE_MAGIC);
    writer.u32(u32::try_from(metrics.peak_open_fds).unwrap_or(u32::MAX));
    writer.u64(metrics.peak_in_flight_bytes);
    writer.u32(u32::try_from(metrics.exclusive_admissions).unwrap_or(u32::MAX));
    writer.u32(u32::try_from(pages.len()).map_err(|_| {
        NativeError::new(NativeErrorCode::TooLarge, "Prepared page count overflow")
    })?);
    for page in pages {
        match page {
            PreparedPage::Image {
                page,
                page_size,
                placement,
                rotation_degrees,
            } => {
                writer.u8(1);
                writer.u32(page.width);
                writer.u32(page.height);
                writer.u32(page.dpi_x);
                writer.u32(page.dpi_y);
                writer.u8(color_space_to_tag(page.color_space)?);
                match &page.icc_profile {
                    Some(icc) => {
                        writer.u8(1);
                        writer.bytes(icc)?;
                    }
                    None => writer.u8(0),
                }
                match &page.payload {
                    ImagePayload::RawFlate {
                        data,
                        decode_params,
                    } => {
                        writer.u8(1);
                        writer.bytes(decode_params.as_bytes())?;
                        writer.bytes(data)?;
                    }
                    ImagePayload::Jpeg { data } => {
                        writer.u8(2);
                        writer.bytes(data)?;
                    }
                    ImagePayload::Jpx { data } => {
                        writer.u8(3);
                        writer.bytes(data)?;
                    }
                    ImagePayload::Bilevel(stream) => {
                        writer.u8(4);
                        writer.bilevel(stream)?;
                    }
                }
                match page_size {
                    Some(size) => {
                        writer.u8(1);
                        writer.page_size(size);
                    }
                    None => writer.u8(0),
                }
                match placement {
                    Some(place) => {
                        writer.u8(1);
                        writer.placement(place);
                    }
                    None => writer.u8(0),
                }
                writer.u16(*rotation_degrees);
            }
            // Tags 2 and 3 retain their original wire format. Tags 6 and 7
            // carry the same layers followed by a shared PDF placement.
            PreparedPage::Layered(layered) => {
                writer.u8(if layered.placement.is_some() { 6 } else { 2 });
                writer.page_size(&layered.page_size);
                writer.layered_image(&layered.background)?;
                writer.bilevel(&layered.foreground_mask)?;
                writer.opt_rgb(layered.foreground_color);
                if let Some(placement) = &layered.placement {
                    writer.placement(placement);
                }
            }
            PreparedPage::SoftLayered(soft) => {
                writer.u8(if soft.placement.is_some() { 7 } else { 3 });
                writer.page_size(&soft.page_size);
                writer.layered_image(&soft.background)?;
                writer.u32(soft.foreground_alpha.width);
                writer.u32(soft.foreground_alpha.height);
                writer.bytes(soft.foreground_alpha.decode_params.as_bytes())?;
                writer.bytes(&soft.foreground_alpha.data)?;
                writer.opt_rgb(soft.foreground_color);
                if let Some(placement) = &soft.placement {
                    writer.placement(placement);
                }
            }
            PreparedPage::AffineMaskedLayered(affine) => {
                writer.u8(4);
                writer.page_size(&affine.page_size);
                writer.layered_image(&affine.background)?;
                writer.layered_image(&affine.foreground)?;
                writer.bilevel(&affine.foreground_mask)?;
                for value in affine.foreground_matrix {
                    writer.f64(value);
                }
            }
            PreparedPage::Mask(mask) => {
                writer.u8(5);
                writer.page_size(&mask.page_size);
                writer.bilevel(&mask.foreground_mask)?;
            }
        }
    }
    Ok(writer.buf)
}

enum BilevelPayloadRef<'a> {
    PdfJbig2 {
        data: &'a [u8],
        decode: PdfBilevelDecode,
    },
    Jbig2(&'a [u8]),
    CcittG4(&'a [u8]),
    Flate(&'a [u8]),
}

struct BilevelStreamRef<'a> {
    width: u32,
    height: u32,
    payload: BilevelPayloadRef<'a>,
}

impl BilevelStreamRef<'_> {
    fn to_owned_stream(&self) -> BilevelStream {
        let payload = match self.payload {
            BilevelPayloadRef::PdfJbig2 { data, decode } => BilevelPayload::PdfJbig2 {
                data: data.to_vec(),
                decode,
            },
            BilevelPayloadRef::Jbig2(data) => BilevelPayload::Jbig2(data.to_vec()),
            BilevelPayloadRef::CcittG4(data) => BilevelPayload::CcittG4(data.to_vec()),
            BilevelPayloadRef::Flate(data) => BilevelPayload::Flate(data.to_vec()),
        };
        BilevelStream {
            width: self.width,
            height: self.height,
            payload,
        }
    }
}

enum LayeredImagePayloadRef<'a> {
    RawFlate {
        data: &'a [u8],
        decode_params: &'a str,
    },
    Jpeg {
        data: &'a [u8],
    },
    Jpx {
        data: &'a [u8],
    },
}

struct LayeredPdfImageRef<'a> {
    width: u32,
    height: u32,
    color_space: &'static str,
    payload: LayeredImagePayloadRef<'a>,
}

impl LayeredPdfImageRef<'_> {
    fn to_owned_image(&self) -> LayeredPdfImage {
        let payload = match self.payload {
            LayeredImagePayloadRef::RawFlate {
                data,
                decode_params,
            } => LayeredImagePayload::RawFlate {
                data: data.to_vec(),
                decode_params: decode_params.to_owned(),
            },
            LayeredImagePayloadRef::Jpeg { data } => LayeredImagePayload::Jpeg {
                data: data.to_vec(),
            },
            LayeredImagePayloadRef::Jpx { data } => LayeredImagePayload::Jpx {
                data: data.to_vec(),
            },
        };
        LayeredPdfImage {
            width: self.width,
            height: self.height,
            color_space: self.color_space,
            payload,
        }
    }
}

enum ImagePayloadRef<'a> {
    RawFlate {
        data: &'a [u8],
        decode_params: &'a str,
    },
    Jpeg {
        data: &'a [u8],
    },
    Jpx {
        data: &'a [u8],
    },
    Bilevel(BilevelStreamRef<'a>),
}

struct ImagePageRef<'a> {
    width: u32,
    height: u32,
    dpi_x: u32,
    dpi_y: u32,
    color_space: &'static str,
    icc_profile: Option<&'a [u8]>,
    payload: ImagePayloadRef<'a>,
}

struct SoftMaskStreamRef<'a> {
    width: u32,
    height: u32,
    data: &'a [u8],
    decode_params: &'a str,
}

enum PreparedPageRef<'a> {
    Image {
        page: ImagePageRef<'a>,
        page_size: Option<PdfPageSize>,
        placement: Option<PdfImagePlacement>,
        rotation_degrees: u16,
    },
    Layered {
        page_size: PdfPageSize,
        placement: Option<PdfImagePlacement>,
        background: LayeredPdfImageRef<'a>,
        foreground_mask: BilevelStreamRef<'a>,
        foreground_color: Option<[u8; 3]>,
    },
    SoftLayered {
        page_size: PdfPageSize,
        placement: Option<PdfImagePlacement>,
        background: LayeredPdfImageRef<'a>,
        foreground_alpha: SoftMaskStreamRef<'a>,
        foreground_color: Option<[u8; 3]>,
    },
    AffineMaskedLayered {
        page_size: PdfPageSize,
        background: LayeredPdfImageRef<'a>,
        foreground: LayeredPdfImageRef<'a>,
        foreground_mask: BilevelStreamRef<'a>,
        foreground_matrix: [f64; 6],
    },
    Mask {
        page_size: PdfPageSize,
        foreground_mask: BilevelStreamRef<'a>,
    },
}

impl PreparedPageRef<'_> {
    fn to_owned_page(&self) -> PreparedPage {
        match self {
            Self::Image {
                page,
                page_size,
                placement,
                rotation_degrees,
            } => {
                let payload = match &page.payload {
                    ImagePayloadRef::RawFlate {
                        data,
                        decode_params,
                    } => ImagePayload::RawFlate {
                        data: data.to_vec(),
                        decode_params: (*decode_params).to_owned(),
                    },
                    ImagePayloadRef::Jpeg { data } => ImagePayload::Jpeg {
                        data: data.to_vec(),
                    },
                    ImagePayloadRef::Jpx { data } => ImagePayload::Jpx {
                        data: data.to_vec(),
                    },
                    ImagePayloadRef::Bilevel(stream) => {
                        ImagePayload::Bilevel(stream.to_owned_stream())
                    }
                };
                PreparedPage::Image {
                    page: ImagePage {
                        width: page.width,
                        height: page.height,
                        dpi_x: page.dpi_x,
                        dpi_y: page.dpi_y,
                        color_space: page.color_space,
                        icc_profile: page.icc_profile.map(<[u8]>::to_vec),
                        payload,
                    },
                    page_size: *page_size,
                    placement: *placement,
                    rotation_degrees: *rotation_degrees,
                }
            }
            Self::Layered {
                page_size,
                placement,
                background,
                foreground_mask,
                foreground_color,
            } => PreparedPage::Layered(Box::new(LayeredPdfPage {
                page_size: *page_size,
                placement: *placement,
                background: background.to_owned_image(),
                foreground_mask: foreground_mask.to_owned_stream(),
                foreground_color: *foreground_color,
            })),
            Self::SoftLayered {
                page_size,
                placement,
                background,
                foreground_alpha,
                foreground_color,
            } => PreparedPage::SoftLayered(Box::new(SoftLayeredPdfPage {
                page_size: *page_size,
                placement: *placement,
                background: background.to_owned_image(),
                foreground_alpha: SoftMaskStream {
                    width: foreground_alpha.width,
                    height: foreground_alpha.height,
                    data: foreground_alpha.data.to_vec(),
                    decode_params: foreground_alpha.decode_params.to_owned(),
                },
                foreground_color: *foreground_color,
            })),
            Self::AffineMaskedLayered {
                page_size,
                background,
                foreground,
                foreground_mask,
                foreground_matrix,
            } => PreparedPage::AffineMaskedLayered(Box::new(AffineMaskedLayeredPdfPage {
                page_size: *page_size,
                background: background.to_owned_image(),
                foreground: foreground.to_owned_image(),
                foreground_mask: foreground_mask.to_owned_stream(),
                foreground_matrix: *foreground_matrix,
            })),
            Self::Mask {
                page_size,
                foreground_mask,
            } => PreparedPage::Mask(MaskPdfPage {
                page_size: *page_size,
                foreground_mask: foreground_mask.to_owned_stream(),
            }),
        }
    }
}

fn decode_prepared_page_batch_ref(
    bytes: &[u8],
) -> Result<(Vec<PreparedPageRef<'_>>, PipelineMetrics)> {
    let mut reader = BinReader::new(bytes);
    let magic = reader.take(PREPARED_PAGE_MAGIC.len())?;
    if magic != PREPARED_PAGE_MAGIC {
        return Err(Box::new(NativeError::new(
            NativeErrorCode::InvalidRequest,
            "Invalid prepared page magic header",
        )));
    }
    let peak_open_fds = reader.u32()? as usize;
    let peak_in_flight_bytes = reader.u64()?;
    let exclusive_admissions = reader.u32()? as usize;
    let count = reader.u32()? as usize;
    let mut pages = Vec::with_capacity(count);
    for _ in 0..count {
        let page = match reader.u8()? {
            1 => {
                let width = reader.u32()?;
                let height = reader.u32()?;
                let dpi_x = reader.u32()?;
                let dpi_y = reader.u32()?;
                let color_space = tag_to_color_space(reader.u8()?)?;
                let icc_profile = match reader.u8()? {
                    0 => None,
                    1 => Some(reader.bytes_slice()?),
                    other => {
                        return Err(Box::new(NativeError::new(
                            NativeErrorCode::InvalidRequest,
                            format!("Invalid ICC presence tag: {other}"),
                        )))
                    }
                };
                let payload = match reader.u8()? {
                    1 => {
                        let decode_params = reader.str_slice()?;
                        let data = reader.bytes_slice()?;
                        ImagePayloadRef::RawFlate {
                            data,
                            decode_params,
                        }
                    }
                    2 => ImagePayloadRef::Jpeg {
                        data: reader.bytes_slice()?,
                    },
                    3 => ImagePayloadRef::Jpx {
                        data: reader.bytes_slice()?,
                    },
                    4 => ImagePayloadRef::Bilevel(reader.bilevel_ref()?),
                    other => {
                        return Err(Box::new(NativeError::new(
                            NativeErrorCode::InvalidRequest,
                            format!("Invalid ImagePayload tag: {other}"),
                        )))
                    }
                };
                let page_size = match reader.u8()? {
                    0 => None,
                    1 => Some(reader.page_size()?),
                    other => {
                        return Err(Box::new(NativeError::new(
                            NativeErrorCode::InvalidRequest,
                            format!("Invalid page_size presence tag: {other}"),
                        )))
                    }
                };
                let placement = match reader.u8()? {
                    0 => None,
                    1 => Some(reader.placement()?),
                    other => {
                        return Err(Box::new(NativeError::new(
                            NativeErrorCode::InvalidRequest,
                            format!("Invalid placement presence tag: {other}"),
                        )))
                    }
                };
                let rotation_degrees = reader.u16()?;
                PreparedPageRef::Image {
                    page: ImagePageRef {
                        width,
                        height,
                        dpi_x,
                        dpi_y,
                        color_space,
                        icc_profile,
                        payload,
                    },
                    page_size,
                    placement,
                    rotation_degrees,
                }
            }
            tag @ (2 | 6) => {
                let page_size = reader.page_size()?;
                let background = reader.layered_image_ref()?;
                let foreground_mask = reader.bilevel_ref()?;
                let foreground_color = reader.opt_rgb()?;
                PreparedPageRef::Layered {
                    page_size,
                    placement: (tag == 6).then(|| reader.placement()).transpose()?,
                    background,
                    foreground_mask,
                    foreground_color,
                }
            }
            tag @ (3 | 7) => {
                let page_size = reader.page_size()?;
                let background = reader.layered_image_ref()?;
                let width = reader.u32()?;
                let height = reader.u32()?;
                let decode_params = reader.str_slice()?;
                let data = reader.bytes_slice()?;
                let foreground_color = reader.opt_rgb()?;
                PreparedPageRef::SoftLayered {
                    page_size,
                    placement: (tag == 7).then(|| reader.placement()).transpose()?,
                    background,
                    foreground_alpha: SoftMaskStreamRef {
                        width,
                        height,
                        data,
                        decode_params,
                    },
                    foreground_color,
                }
            }
            4 => {
                let page_size = reader.page_size()?;
                let background = reader.layered_image_ref()?;
                let foreground = reader.layered_image_ref()?;
                let foreground_mask = reader.bilevel_ref()?;
                let foreground_matrix = [
                    reader.f64()?,
                    reader.f64()?,
                    reader.f64()?,
                    reader.f64()?,
                    reader.f64()?,
                    reader.f64()?,
                ];
                PreparedPageRef::AffineMaskedLayered {
                    page_size,
                    background,
                    foreground,
                    foreground_mask,
                    foreground_matrix,
                }
            }
            5 => {
                let page_size = reader.page_size()?;
                let foreground_mask = reader.bilevel_ref()?;
                PreparedPageRef::Mask {
                    page_size,
                    foreground_mask,
                }
            }
            other => {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::InvalidRequest,
                    format!("Invalid PreparedPage tag: {other}"),
                )))
            }
        };
        pages.push(page);
    }
    if reader.pos != bytes.len() {
        return Err(Box::new(NativeError::new(
            NativeErrorCode::InvalidRequest,
            "Trailing bytes in prepared page payload",
        )));
    }
    Ok((
        pages,
        PipelineMetrics {
            peak_open_fds,
            peak_in_flight_bytes,
            peak_concurrent_decodes: 0,
            peak_concurrent_prepares: 0,
            exclusive_admissions,
        },
    ))
}

pub(crate) struct HostPdfSession<W: SparseZeroFillWrite> {
    writer: PdfWriter<OutputLimitWriter<W>>,
    options: PdfBuildOptions,
    page_count: usize,
    processed_specs: usize,
    total_specs: usize,
    sparse_filler: Option<HostSparseFillerPlan>,
    peak_open_fds: usize,
    peak_in_flight_bytes: u64,
    exclusive_admissions: usize,
}

impl<W: SparseZeroFillWrite> HostPdfSession<W> {
    pub(crate) fn begin(sink: W, request: &HostPdfSessionBeginRequest) -> Result<Self> {
        if request.max_pages == 0 {
            return Err(Box::new(NativeError::new(
                NativeErrorCode::InvalidRequest,
                "maxPages must be at least 1",
            )));
        }
        if request.total_specs == 0 {
            return Err(Box::new(NativeError::new(
                NativeErrorCode::InvalidRequest,
                "At least one image input is required",
            )));
        }
        let image_page_width_points =
            validate_image_page_width_points(request.image_page_width_points)?;
        let options = PdfBuildOptions {
            max_pages: usize::try_from(request.max_pages).unwrap_or(usize::MAX),
            max_output_bytes: request.max_output_bytes,
            allow_large_output: request.allow_large_output,
            provenance_stamp_hex: request.provenance_stamp_hex.clone(),
            image_page_width_points,
            ..PdfBuildOptions::default()
        };
        let max_output_bytes = effective_max_output_bytes(&options);
        let limited = OutputLimitWriter::new(sink, max_output_bytes);
        let writer = PdfWriter::new_deferred(
            limited,
            options.provenance_stamp_hex.as_deref(),
            options.image_page_width_points,
        )
        .map_err(map_output_limit_error)?;
        let sparse_filler = request
            .sparse_filler
            .as_ref()
            .map(|filler| HostSparseFillerPlan {
                after_page_specs: usize::try_from(filler.after_page_specs).unwrap_or(usize::MAX),
                byte_length: filler.byte_length,
            });
        Ok(Self {
            writer,
            options,
            page_count: 0,
            processed_specs: 0,
            total_specs: usize::try_from(request.total_specs).unwrap_or(usize::MAX),
            sparse_filler,
            peak_open_fds: 0,
            peak_in_flight_bytes: 0,
            exclusive_admissions: 0,
        })
    }

    pub(crate) fn write_prepared_batch(&mut self, batch_bytes: &[u8]) -> Result<()> {
        let (pages, metrics) = decode_prepared_page_batch_ref(batch_bytes)?;
        if let Some(filler) = self.sparse_filler {
            if filler.after_page_specs == self.processed_specs {
                self.writer
                    .add_sparse_filler_stream(filler.byte_length)
                    .map_err(map_output_limit_error)?;
            }
        }
        for page_ref in &pages {
            let page = page_ref.to_owned_page();
            write_counted_page(&mut self.writer, page, &mut self.page_count, &self.options)
                .map_err(map_output_limit_error)?;
        }
        self.peak_open_fds = self.peak_open_fds.max(metrics.peak_open_fds);
        self.peak_in_flight_bytes = self.peak_in_flight_bytes.max(metrics.peak_in_flight_bytes);
        self.exclusive_admissions = self
            .exclusive_admissions
            .saturating_add(metrics.exclusive_admissions);
        self.processed_specs += 1;
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<(W, HostBuildPdfResponse)> {
        if let Some(filler) = self.sparse_filler {
            if filler.after_page_specs >= self.total_specs {
                self.writer
                    .add_sparse_filler_stream(filler.byte_length)
                    .map_err(map_output_limit_error)?;
            }
        }
        let (limited, bytes_written) = self
            .writer
            .finish_with_bytes_written()
            .map_err(map_output_limit_error)?;
        let mut inner = limited.into_inner();
        inner.flush()?;
        Ok((
            inner,
            HostBuildPdfResponse {
                page_count: self.page_count,
                processed_specs: self.processed_specs,
                bytes_written,
                peak_open_fds: self.peak_open_fds,
                peak_in_flight_bytes: self.peak_in_flight_bytes,
                exclusive_admissions: self.exclusive_admissions,
            },
        ))
    }
}

pub(crate) fn run_host_request_with<W, H>(
    request_bytes: &[u8],
    mut sink: W,
    opener: &mut H,
) -> Result<Vec<u8>>
where
    W: SparseZeroFillWrite + Seek,
    H: HostInputOpener,
{
    let parsed = parse_host_request(request_bytes)?;
    match parsed.operation {
        HostOperation::BuildPdf(request) => {
            let image_page_width_points =
                validate_image_page_width_points(request.image_page_width_points)?;
            let page_specs = build_host_page_specs(&request)?;
            let options = PdfBuildOptions {
                default_dpi: request.default_dpi,
                max_pages: usize::try_from(request.max_pages).unwrap_or(usize::MAX),
                max_pixels: request.max_pixels,
                max_bilevel_pixels: request.max_bilevel_pixels,
                max_output_bytes: request.max_output_bytes,
                allow_large_output: request.allow_large_output,
                max_tiff_frames: usize::try_from(request.max_tiff_frames).unwrap_or(usize::MAX),
                provenance_stamp_hex: request.provenance_stamp_hex.clone(),
                image_page_width_points,
                worker_threads: 1,
                max_open_input_fds: usize::try_from(request.max_open_input_fds)
                    .unwrap_or(usize::MAX),
                max_in_flight_bytes: request.max_in_flight_bytes,
            };
            let sparse_filler = request.sparse_filler.map(|filler| HostSparseFillerPlan {
                after_page_specs: usize::try_from(filler.after_page_specs).unwrap_or(usize::MAX),
                byte_length: filler.byte_length,
            });
            let (_sink, summary) = write_pdf_host_specs(
                sink,
                opener,
                page_specs,
                &options,
                request.max_input_bytes,
                request.max_exclusive_page_bytes,
                sparse_filler,
            )?;
            let response = HostBuildPdfResponse::from(summary);
            Ok(serde_json::to_vec(&response)?)
        }
        HostOperation::CombineTiff(request) => {
            if request.max_pages == 0 || request.max_pixels == 0 {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::InvalidRequest,
                    "TIFF combine limits must be positive",
                )));
            }
            if request.max_open_input_fds == 0 || request.max_in_flight_bytes == 0 {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::InvalidRequest,
                    "Pipeline admission limits must be positive",
                )));
            }
            let items: Vec<HostInputRef> = request
                .items
                .into_iter()
                .map(|item| HostInputRef {
                    source_index: item.source_index,
                    file_name: item.file_name,
                })
                .collect();
            let (_sink, summary) = combine_tiff_host_specs(
                sink,
                opener,
                items,
                request.max_pixels,
                usize::try_from(request.max_pages).unwrap_or(usize::MAX),
                request.dpi,
                usize::try_from(request.max_open_input_fds).unwrap_or(usize::MAX),
                request.max_in_flight_bytes,
                request.max_exclusive_page_bytes,
            )?;
            let response = HostBuildPdfResponse::from(summary);
            Ok(serde_json::to_vec(&response)?)
        }
        HostOperation::ConvertImage(request) => {
            if request.max_pixels == 0 {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::InvalidRequest,
                    "Pixel limit must be positive",
                )));
            }
            opener.check_cancelled()?;
            match request.format {
                HostConvertFormat::TiffSingle => {
                    if request.max_open_input_fds == 0 || request.max_in_flight_bytes == 0 {
                        return Err(Box::new(NativeError::new(
                            NativeErrorCode::InvalidRequest,
                            "Pipeline admission limits must be positive",
                        )));
                    }
                    let items = vec![HostInputRef {
                        source_index: request.source_index,
                        file_name: request.file_name,
                    }];
                    let (_sink, summary, first_page_meta) =
                        combine_tiff_host_specs_with_first_page_meta(
                            sink,
                            opener,
                            items,
                            request.max_pixels,
                            1,
                            request.dpi,
                            usize::try_from(request.max_open_input_fds).unwrap_or(usize::MAX),
                            request.max_in_flight_bytes,
                            request.max_exclusive_page_bytes,
                        )?;
                    let meta = first_page_meta.ok_or_else(|| {
                        NativeError::new(
                            NativeErrorCode::NativeFailure,
                            "Single-page TIFF conversion produced no encoded page metadata",
                        )
                    })?;
                    let response = HostConvertImageResponse {
                        width: meta.width,
                        height: meta.height,
                        channels: meta.channels,
                        bytes_written: summary.bytes_written,
                    };
                    Ok(serde_json::to_vec(&response)?)
                }
                HostConvertFormat::Png => {
                    let source_ref = HostInputRef {
                        source_index: request.source_index,
                        file_name: request.file_name,
                    };
                    let (reader, file_len) = opener.open(&source_ref)?;
                    let (width, height, channels) = encode_netpbm_reader_as_png_with_dpi(
                        reader,
                        file_len,
                        &mut sink,
                        request.max_pixels,
                        request.dpi,
                    )?;
                    sink.flush()?;
                    let bytes_written = sink.seek(SeekFrom::End(0))?;
                    let response = HostConvertImageResponse {
                        width,
                        height,
                        channels,
                        bytes_written,
                    };
                    Ok(serde_json::to_vec(&response)?)
                }
                HostConvertFormat::Jpeg => {
                    let quality = request.jpeg_quality.unwrap_or(90).clamp(1, 100);
                    let source_ref = HostInputRef {
                        source_index: request.source_index,
                        file_name: request.file_name,
                    };
                    let (reader, file_len) = opener.open(&source_ref)?;
                    let (width, height, channels) = encode_netpbm_reader_as_jpeg(
                        reader,
                        file_len,
                        &mut sink,
                        request.max_pixels,
                        request.dpi,
                        quality,
                    )?;
                    sink.flush()?;
                    let bytes_written = sink.seek(SeekFrom::End(0))?;
                    let response = HostConvertImageResponse {
                        width,
                        height,
                        channels,
                        bytes_written,
                    };
                    Ok(serde_json::to_vec(&response)?)
                }
            }
        }
        HostOperation::ProbeNetpbm {
            source_index,
            max_pixels,
        } => {
            if max_pixels == 0 {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::InvalidRequest,
                    "Pixel limit must be positive",
                )));
            }
            opener.check_cancelled()?;
            let source_ref = HostInputRef {
                source_index,
                file_name: format!("netpbm-{source_index}"),
            };
            let (reader, _file_len) = opener.open(&source_ref)?;
            let probe = probe_netpbm_reader(reader, max_pixels)?;
            Ok(serde_json::to_vec(&probe)?)
        }
        HostOperation::PreparePage(request) => {
            if request.max_pixels == 0 || request.max_bilevel_pixels == 0 {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::InvalidRequest,
                    "Pixel limits must be positive",
                )));
            }
            if request.max_input_bytes == 0 {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::InvalidRequest,
                    "maxInputBytes must be positive",
                )));
            }
            if request.max_open_input_fds == 0 || request.max_in_flight_bytes == 0 {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::InvalidRequest,
                    "Pipeline admission limits must be positive",
                )));
            }
            let spec = build_single_host_page_spec(&request.spec)?;
            let options = PdfBuildOptions {
                default_dpi: request.default_dpi,
                max_pages: usize::MAX,
                max_pixels: request.max_pixels,
                max_bilevel_pixels: request.max_bilevel_pixels,
                max_output_bytes: u64::MAX,
                allow_large_output: true,
                max_tiff_frames: usize::try_from(request.max_tiff_frames).unwrap_or(usize::MAX),
                provenance_stamp_hex: None,
                image_page_width_points: None,
                worker_threads: 1,
                max_open_input_fds: usize::try_from(request.max_open_input_fds)
                    .unwrap_or(usize::MAX),
                max_in_flight_bytes: request.max_in_flight_bytes,
            };
            let (pages, metrics) = prepare_host_page_spec(
                opener,
                spec,
                &options,
                request.max_input_bytes,
                request.max_exclusive_page_bytes,
            )?;
            encode_prepared_page_batch(&pages, metrics)
        }
        HostOperation::PdfSessionBegin(_)
        | HostOperation::PdfSessionFinish
        | HostOperation::PdfSessionAbort => Err(Box::new(NativeError::new(
            NativeErrorCode::InvalidRequest,
            "PDF streaming session operations must be dispatched through the stateful host session",
        ))),
        HostOperation::ReadSourceRange {
            source_index,
            offset,
            len,
        } => {
            if offset > MAX_SAFE_HOST_OFFSET
                || offset
                    .checked_add(len)
                    .is_none_or(|end| end > MAX_SAFE_HOST_OFFSET)
            {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::TooLarge,
                    format!("Host read range exceeds safe 64-bit offset ceiling: offset={offset}, len={len}"),
                )));
            }
            if len > MAX_SOURCE_RANGE_PROBE_BYTES as u64 {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::TooLarge,
                    format!(
                        "Host read range exceeds {MAX_SOURCE_RANGE_PROBE_BYTES}-byte probe cap"
                    ),
                )));
            }
            let len_usize = usize::try_from(len).map_err(|_| {
                NativeError::new(
                    NativeErrorCode::TooLarge,
                    format!("Host read range exceeds addressable allocation size: len={len}"),
                )
            })?;
            opener.check_cancelled()?;
            let source_ref = HostInputRef {
                source_index,
                file_name: format!("source-{source_index}"),
            };
            let (mut reader, file_len) = opener.open(&source_ref)?;
            let end = offset.checked_add(len).ok_or_else(|| {
                NativeError::new(NativeErrorCode::InvalidRequest, "Host read offset overflow")
            })?;
            if end > file_len {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::Io,
                    format!("Host read range {offset}..{end} exceeds input length {file_len}"),
                )));
            }
            reader.seek(SeekFrom::Start(offset))?;
            let mut buffer = vec![0u8; len_usize];
            reader.read_exact(&mut buffer)?;
            Ok(buffer)
        }
    }
}

#[cfg(all(
    target_family = "wasm",
    target_os = "unknown",
    feature = "wasm-host-io"
))]
mod wasm_imports {
    use super::*;
    use crate::wasm::{
        clear_last_result, set_error_envelope, LAST_OUTPUT, MAX_REQUEST_BYTES, REQUEST_ALLOCATION,
    };
    use evb_native_support::NativeErrorEnvelope;
    use std::{
        cell::RefCell,
        io::{self, BufWriter, Write},
        slice,
    };

    thread_local! {
        static HOST_PDF_SESSION: RefCell<Option<HostPdfSession<BufWriter<WasmHostSink>>>> =
            const { RefCell::new(None) };
    }

    // Offsets are f64 so the host needs no BigInt; IEEE 754 f64 represents every
    // integer byte offset losslessly up to 2^53 - 1 (~8 PiB).
    #[link(wasm_import_module = "evb_host")]
    extern "C" {
        fn evb_host_input_open(source_index: u32) -> i32;
        fn evb_host_input_len(handle: i32) -> f64;
        fn evb_host_input_read(handle: i32, offset: f64, pointer: *mut u8, len: usize) -> i32;
        fn evb_host_input_close(handle: i32) -> i32;
        fn evb_host_sink_write(offset: f64, pointer: *const u8, len: usize) -> i32;
        fn evb_host_sink_zero_fill(offset: f64, len: f64) -> i32;
        fn evb_host_progress(processed: u32, total: u32) -> i32;
        fn evb_host_last_error(pointer: *mut u8, max_len: usize) -> usize;
    }

    fn read_host_last_error() -> Option<String> {
        let mut buffer = [0u8; 1024];
        let written = unsafe { evb_host_last_error(buffer.as_mut_ptr(), buffer.len()) };
        let written = written.min(buffer.len());
        if written == 0 {
            None
        } else {
            Some(String::from_utf8_lossy(&buffer[..written]).into_owned())
        }
    }

    fn map_host_status(status: i32, fallback_message: &str) -> NativeError {
        let code = match status {
            HOST_ERR_TOO_LARGE => NativeErrorCode::TooLarge,
            HOST_ERR_NATIVE_FAILURE => NativeErrorCode::NativeFailure,
            HOST_ERR_INVALID_REQUEST => NativeErrorCode::InvalidRequest,
            HOST_ERR_CANCELLED | HOST_ERR_IO => NativeErrorCode::Io,
            _ => NativeErrorCode::NativeFailure,
        };
        let message = read_host_last_error().unwrap_or_else(|| {
            if status == HOST_ERR_CANCELLED {
                "PDF image combine was cancelled".to_string()
            } else {
                fallback_message.to_string()
            }
        });
        NativeError::new(code, message)
    }

    fn map_host_status_io(status: i32, fallback_message: &str) -> io::Error {
        io::Error::other(map_host_status(status, fallback_message))
    }

    struct WasmHostInputFile {
        handle: i32,
        len: u64,
        pos: u64,
    }

    impl Drop for WasmHostInputFile {
        fn drop(&mut self) {
            if self.handle >= 0 {
                let _ = unsafe { evb_host_input_close(self.handle) };
                self.handle = -1;
            }
        }
    }

    impl Read for WasmHostInputFile {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() || self.pos >= self.len {
                return Ok(0);
            }
            let remaining = self.len - self.pos;
            let to_read = (buf.len() as u64).min(remaining).min(i32::MAX as u64) as usize;
            if self.pos > MAX_SAFE_HOST_OFFSET
                || self
                    .pos
                    .checked_add(to_read as u64)
                    .is_none_or(|end| end > MAX_SAFE_HOST_OFFSET)
            {
                return Err(io::Error::other(NativeError::new(
                    NativeErrorCode::TooLarge,
                    "Host input read offset exceeds safe 64-bit integer range",
                )));
            }
            let status = unsafe {
                evb_host_input_read(self.handle, self.pos as f64, buf.as_mut_ptr(), to_read)
            };
            if status < 0 {
                return Err(map_host_status_io(
                    status,
                    "The host could not read the input file",
                ));
            }
            let read_bytes = status as usize;
            if read_bytes > to_read {
                return Err(io::Error::other(NativeError::new(
                    NativeErrorCode::Io,
                    "The host reported more bytes read than requested",
                )));
            }
            self.pos += read_bytes as u64;
            Ok(read_bytes)
        }
    }

    impl Seek for WasmHostInputFile {
        fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
            let next: i128 = match style {
                SeekFrom::Start(offset) => i128::from(offset),
                SeekFrom::End(delta) => i128::from(self.len) + i128::from(delta),
                SeekFrom::Current(delta) => i128::from(self.pos) + i128::from(delta),
            };
            if next < 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Invalid seek to a negative position",
                ));
            }
            let next_u64 = u64::try_from(next)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Seek offset overflow"))?;
            if next_u64 > MAX_SAFE_HOST_OFFSET {
                return Err(io::Error::other(NativeError::new(
                    NativeErrorCode::TooLarge,
                    "Seek offset exceeds safe 64-bit integer range",
                )));
            }
            self.pos = next_u64;
            Ok(self.pos)
        }
    }

    struct WasmHostOpener;

    impl HostInputOpener for WasmHostOpener {
        type Reader = WasmHostInputFile;

        fn open(&mut self, source: &HostInputRef) -> Result<(Self::Reader, u64)> {
            let handle = unsafe { evb_host_input_open(source.source_index) };
            if handle < 0 {
                return Err(Box::new(map_host_status(
                    handle,
                    "The host could not open the input file",
                )));
            }
            let raw_len = unsafe { evb_host_input_len(handle) };
            if !(raw_len.is_finite() && raw_len >= 0.0 && raw_len <= MAX_SAFE_HOST_OFFSET as f64) {
                let _ = unsafe { evb_host_input_close(handle) };
                return Err(Box::new(map_host_status(
                    HOST_ERR_IO,
                    "The host returned an invalid input length",
                )));
            }
            let len = raw_len as u64;
            Ok((
                WasmHostInputFile {
                    handle,
                    len,
                    pos: 0,
                },
                len,
            ))
        }

        fn check_cancelled(&mut self) -> Result<()> {
            // 0xFFFF_FFFF sentinel tells the host to only check cancellation
            // without emitting a synthetic progress line.
            let status = unsafe { evb_host_progress(u32::MAX, u32::MAX) };
            if status == 0 {
                Ok(())
            } else {
                Err(Box::new(map_host_status(
                    status,
                    "PDF image combine was cancelled",
                )))
            }
        }

        fn report_progress(&mut self, processed: usize, total: usize) -> Result<()> {
            let status = unsafe {
                evb_host_progress(
                    u32::try_from(processed).unwrap_or(u32::MAX - 1),
                    u32::try_from(total).unwrap_or(u32::MAX - 1),
                )
            };
            if status == 0 {
                Ok(())
            } else {
                Err(Box::new(map_host_status(
                    status,
                    "PDF image combine was cancelled",
                )))
            }
        }
    }

    struct WasmHostSink {
        offset: u64,
        len: u64,
    }

    impl WasmHostSink {
        fn new() -> Self {
            Self { offset: 0, len: 0 }
        }
    }

    impl Write for WasmHostSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            let next_offset = self
                .offset
                .checked_add(buf.len() as u64)
                .ok_or_else(|| io::Error::other("Host sink offset overflow"))?;
            if next_offset > MAX_SAFE_HOST_OFFSET {
                return Err(io::Error::other(NativeError::new(
                    NativeErrorCode::TooLarge,
                    "Host sink write exceeds safe 64-bit integer range",
                )));
            }
            let status =
                unsafe { evb_host_sink_write(self.offset as f64, buf.as_ptr(), buf.len()) };
            if status != 0 {
                return Err(map_host_status_io(
                    status,
                    "The host could not write staged output",
                ));
            }
            self.offset = next_offset;
            if next_offset > self.len {
                self.len = next_offset;
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for WasmHostSink {
        fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
            let next: i128 = match style {
                SeekFrom::Start(offset) => i128::from(offset),
                SeekFrom::End(delta) => i128::from(self.len) + i128::from(delta),
                SeekFrom::Current(delta) => i128::from(self.offset) + i128::from(delta),
            };
            if next < 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Invalid host sink seek to a negative position",
                ));
            }
            let next_u64 = u64::try_from(next).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "Host sink seek overflow")
            })?;
            if next_u64 > MAX_SAFE_HOST_OFFSET {
                return Err(io::Error::other(NativeError::new(
                    NativeErrorCode::TooLarge,
                    "Host sink seek offset exceeds safe 64-bit integer range",
                )));
            }
            self.offset = next_u64;
            Ok(self.offset)
        }
    }

    impl SparseZeroFillWrite for WasmHostSink {
        fn write_zero_gap(&mut self, len: u64) -> io::Result<()> {
            if len == 0 {
                return Ok(());
            }
            let next_offset = self
                .offset
                .checked_add(len)
                .ok_or_else(|| io::Error::other("Host sink sparse offset overflow"))?;
            if next_offset > MAX_SAFE_HOST_OFFSET {
                return Err(io::Error::other(NativeError::new(
                    NativeErrorCode::TooLarge,
                    "Host sink sparse gap exceeds safe 64-bit integer range",
                )));
            }
            let status = unsafe { evb_host_sink_zero_fill(self.offset as f64, len as f64) };
            if status != 0 {
                return Err(map_host_status_io(
                    status,
                    "The host could not extend staged PDF output",
                ));
            }
            self.offset = next_offset;
            if next_offset > self.len {
                self.len = next_offset;
            }
            Ok(())
        }
    }

    fn envelope_from_host_error(error: &(dyn std::error::Error + 'static)) -> NativeErrorEnvelope {
        if let Some(native_error) = error.downcast_ref::<NativeError>() {
            return NativeErrorEnvelope {
                code: native_error.code,
                message: native_error.message.clone(),
            };
        }
        if let Some(io_error) = error.downcast_ref::<io::Error>() {
            if let Some(native_error) = io_error
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<NativeError>())
            {
                return NativeErrorEnvelope {
                    code: native_error.code,
                    message: native_error.message.clone(),
                };
            }
        }
        NativeErrorEnvelope::from_error(error)
    }

    #[no_mangle]
    pub extern "C" fn evb_pdf_image_combine_host_abi_version() -> u32 {
        HOST_ABI_VERSION
    }

    #[no_mangle]
    pub unsafe extern "C" fn evb_pdf_image_combine_build_pdf_host(
        request_pointer: *const u8,
        request_len: usize,
    ) -> i32 {
        clear_last_result();
        if request_pointer.is_null() || request_len == 0 || request_len > MAX_REQUEST_BYTES {
            set_error_envelope(NativeErrorEnvelope {
                code: NativeErrorCode::TooLarge,
                message: "Image-combine host WASM request exceeds the admission ceiling"
                    .to_string(),
            });
            return -1;
        }
        if !REQUEST_ALLOCATION.with(|allocation| allocation.matches(request_pointer, request_len)) {
            set_error_envelope(NativeErrorEnvelope {
                code: NativeErrorCode::InvalidRequest,
                message: "Image-combine host WASM request does not match the live allocation"
                    .to_string(),
            });
            return -1;
        }
        let request = slice::from_raw_parts(request_pointer, request_len);
        match std::panic::catch_unwind(|| {
            if request.starts_with(PREPARED_PAGE_MAGIC) {
                return HOST_PDF_SESSION.with(|slot| {
                    let mut guard = slot.borrow_mut();
                    let session = guard.as_mut().ok_or_else(|| {
                        Box::new(NativeError::new(
                            NativeErrorCode::InvalidRequest,
                            "No active PDF streaming session for prepared page batch",
                        )) as Box<dyn std::error::Error>
                    })?;
                    session.write_prepared_batch(request)?;
                    Ok(Vec::new())
                });
            }
            let parsed = parse_host_request(request)?;
            match parsed.operation {
                HostOperation::PdfSessionBegin(begin_req) => HOST_PDF_SESSION.with(|slot| {
                    let sink = BufWriter::with_capacity(1 << 20, WasmHostSink::new());
                    let session = HostPdfSession::begin(sink, &begin_req)?;
                    *slot.borrow_mut() = Some(session);
                    Ok(Vec::new())
                }),
                HostOperation::PdfSessionFinish => HOST_PDF_SESSION.with(|slot| {
                    let session = slot.borrow_mut().take().ok_or_else(|| {
                        Box::new(NativeError::new(
                            NativeErrorCode::InvalidRequest,
                            "No active PDF streaming session to finish",
                        )) as Box<dyn std::error::Error>
                    })?;
                    let (_sink, response) = session.finish()?;
                    Ok(serde_json::to_vec(&response)?)
                }),
                HostOperation::PdfSessionAbort => HOST_PDF_SESSION.with(|slot| {
                    *slot.borrow_mut() = None;
                    Ok(Vec::new())
                }),
                _ => {
                    let sink = BufWriter::with_capacity(1 << 20, WasmHostSink::new());
                    let mut opener = WasmHostOpener;
                    run_host_request_with(request, sink, &mut opener)
                }
            }
        }) {
            Ok(Ok(output)) => {
                LAST_OUTPUT.with(|slot| *slot.borrow_mut() = output);
                0
            }
            Ok(Err(error)) => {
                set_error_envelope(envelope_from_host_error(error.as_ref()));
                -1
            }
            Err(_) => {
                set_error_envelope(NativeErrorEnvelope {
                    code: NativeErrorCode::Panic,
                    message: "Native image combine host engine panicked".to_string(),
                });
                -1
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netpbm::NetpbmProbe;
    use serde_json::{json, Value};
    use std::{
        collections::BTreeMap,
        io::{self, Cursor, Write},
        path::Path,
    };
    use ts_rs::{Config, TypeVisitor, TS};

    struct WireDeclarations<'a> {
        config: &'a Config,
        types: BTreeMap<String, String>,
    }

    impl TypeVisitor for WireDeclarations<'_> {
        fn visit<T: TS + 'static + ?Sized>(&mut self) {
            if T::output_path().is_some() {
                let name = T::ident(self.config);
                if let std::collections::btree_map::Entry::Vacant(entry) = self.types.entry(name) {
                    entry.insert(T::decl(self.config));
                    T::visit_dependencies(self);
                }
            }
        }
    }

    #[test]
    fn generated_wasm_host_typescript_is_current() {
        let config = Config::new().with_large_int("number");
        let mut declarations = WireDeclarations {
            config: &config,
            types: BTreeMap::new(),
        };
        declarations.visit::<HostCombineRequest>();
        declarations.visit::<HostBuildPdfResponse>();
        declarations.visit::<HostConvertImageResponse>();
        declarations.visit::<NetpbmProbe>();
        let mut generated = String::from(
            "// Generated from the evb-pdf-image-combine Rust types; do not edit.\n\
             // Regenerate with `EVB_UPDATE_GENERATED=1 cargo test --manifest-path native/Cargo.toml -p evb-pdf-image-combine generated_wasm_host_typescript_is_current`.\n",
        );
        for declaration in declarations.types.values() {
            generated.push_str("\nexport ");
            generated.push_str(declaration);
            generated.push('\n');
        }

        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/contracts/pdfImageCombineHostWire.generated.ts");
        if std::env::var("EVB_UPDATE_GENERATED").as_deref() == Ok("1") {
            std::fs::write(&path, &generated).unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(&path).unwrap_or_default(),
            generated,
            "{} is stale; set EVB_UPDATE_GENERATED=1 to regenerate",
            path.display()
        );
    }

    #[test]
    fn host_requests_round_trip_serde_json() {
        let mut build = json!({
            "kind": "build-pdf",
            "maxPages": 2,
            "maxPixels": 400,
            "maxOutputBytes": 4_294_967_300u64,
            "allowLargeOutput": true,
            "maxInputBytes": 400,
            "maxTiffFrames": 2,
            "maxOpenInputFds": 2,
            "maxInFlightBytes": 400,
            "sparseFiller": { "afterPageSpecs": 1, "byteLength": 4_294_967_296u64 },
            "mode": { "kind": "images", "items": [{ "sourceIndex": 0, "fileName": "a.pgm" }] }
        });
        let round_trip = |operation: &Value| {
            let wire = serde_json::to_vec(&json!({ "operation": operation })).unwrap();
            let parsed = parse_host_request(&wire).unwrap();
            let canonical_wire = serde_json::to_vec(&parsed).unwrap();
            let reparsed = parse_host_request(&canonical_wire).unwrap();
            assert_eq!(serde_json::to_vec(&reparsed).unwrap(), canonical_wire);
            serde_json::to_value(parsed).unwrap()["operation"].clone()
        };
        let canonical = round_trip(&build);
        build["defaultDpi"] = Value::Null;
        build["maxBilevelPixels"] = json!(DEFAULT_MAX_BILEVEL_PIXELS);
        build["maxExclusivePageBytes"] = Value::Null;
        build["provenanceStampHex"] = Value::Null;
        build["imagePageWidthPoints"] = Value::Null;
        build["mode"]["items"][0]["rotationDegrees"] = json!(0);
        assert_eq!(canonical, build);

        let prepare = json!({
            "kind": "prepare-page",
            "maxPixels": 400,
            "maxInputBytes": 400,
            "maxTiffFrames": 2,
            "maxOpenInputFds": 2,
            "maxInFlightBytes": 400,
            "spec": {
                "kind": "compact-line",
                "lineNumber": 1,
                "pageNumber": 1,
                "sources": [{ "key": "a", "sourceIndex": 0, "fileName": "a.pgm" }],
                "line": "image\ta"
            }
        });
        assert_eq!(
            round_trip(&prepare)["maxBilevelPixels"],
            DEFAULT_MAX_BILEVEL_PIXELS
        );
        assert_eq!(round_trip(&prepare)["spec"], prepare["spec"]);

        for operation in [
            json!({
                "kind": "combine-tiff", "items": [{ "sourceIndex": 0, "fileName": "a.pgm" }],
                "maxPages": 1, "maxPixels": 400, "maxOpenInputFds": 2, "maxInFlightBytes": 400
            }),
            json!({
                "kind": "convert-image", "format": "tiff-single", "sourceIndex": 0, "fileName": "a.pgm",
                "dpi": null, "maxPixels": 400, "maxOpenInputFds": 2, "maxInFlightBytes": 400
            }),
            json!({ "kind": "probe-netpbm", "sourceIndex": 0, "maxPixels": 400 }),
            json!({
                "kind": "pdf-session-begin", "totalSpecs": 2, "maxPages": 2,
                "maxOutputBytes": 4_294_967_300u64, "allowLargeOutput": true
            }),
            json!({ "kind": "pdf-session-finish" }),
            json!({ "kind": "pdf-session-abort" }),
            json!({ "kind": "read-source-range", "sourceIndex": 0, "offset": 4_294_967_300u64, "len": 5 }),
        ] {
            let canonical = round_trip(&operation);
            for (key, value) in operation.as_object().unwrap() {
                assert_eq!(&canonical[key], value, "operation field {key}");
            }
        }
    }

    #[test]
    fn host_receipts_match_serde_json() {
        let build_json = json!({
            "pageCount": 2, "processedSpecs": 2, "bytesWritten": 4_294_967_300u64,
            "peakOpenFds": 1, "peakInFlightBytes": 400, "exclusiveAdmissions": 0
        });
        let build = HostBuildPdfResponse {
            page_count: 2,
            processed_specs: 2,
            bytes_written: 4_294_967_300,
            peak_open_fds: 1,
            peak_in_flight_bytes: 400,
            exclusive_admissions: 0,
        };
        assert_eq!(serde_json::to_value(&build).unwrap(), build_json);
        assert_eq!(
            serde_json::from_value::<HostBuildPdfResponse>(build_json).unwrap(),
            build
        );

        let convert_json = json!({ "width": 1, "height": 1, "channels": 3, "bytesWritten": 128 });
        let convert = HostConvertImageResponse {
            width: 1,
            height: 1,
            channels: 3,
            bytes_written: 128,
        };
        assert_eq!(serde_json::to_value(&convert).unwrap(), convert_json);
        assert_eq!(
            serde_json::from_value::<HostConvertImageResponse>(convert_json).unwrap(),
            convert
        );

        let probe = probe_netpbm_reader(&b"P6\n1 1\n255\n\x10\x80\x30"[..], 1).unwrap();
        let probe_wire = serde_json::to_vec(&probe).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&probe_wire).unwrap(),
            json!({
                "magic": "P6", "width": 1, "height": 1, "dataOffset": 11,
                "nonWhiteRatio": 1.0, "darkRatio": 0.0, "colorRatio": 1.0, "maxDarkRunRatio": 0.0,
                "minChannel": 16, "maxChannel": 128, "blackRatio": 0.0, "maxBlackRunRatio": 0.0,
                "dominantColor": [16, 128, 48]
            })
        );
    }

    struct SyntheticSparseReader {
        len: u64,
        pos: u64,
        segments: Vec<(u64, Vec<u8>)>,
    }

    impl Read for SyntheticSparseReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() || self.pos >= self.len {
                return Ok(0);
            }
            let remaining = (self.len - self.pos).min(buf.len() as u64) as usize;
            buf[..remaining].fill(0);
            for (seg_start, seg_bytes) in &self.segments {
                let seg_end = *seg_start + seg_bytes.len() as u64;
                let read_start = self.pos;
                let read_end = self.pos + remaining as u64;
                let overlap_start = read_start.max(*seg_start);
                let overlap_end = read_end.min(seg_end);
                if overlap_start < overlap_end {
                    let dst_off = (overlap_start - read_start) as usize;
                    let src_off = (overlap_start - *seg_start) as usize;
                    let count = (overlap_end - overlap_start) as usize;
                    buf[dst_off..dst_off + count]
                        .copy_from_slice(&seg_bytes[src_off..src_off + count]);
                }
            }
            self.pos += remaining as u64;
            Ok(remaining)
        }
    }

    impl Seek for SyntheticSparseReader {
        fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
            let next: i128 = match style {
                SeekFrom::Start(offset) => i128::from(offset),
                SeekFrom::End(delta) => i128::from(self.len) + i128::from(delta),
                SeekFrom::Current(delta) => i128::from(self.pos) + i128::from(delta),
            };
            if next < 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "Negative seek"));
            }
            self.pos = u64::try_from(next)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Seek overflow"))?;
            Ok(self.pos)
        }
    }

    struct RecordingSink {
        offset: u64,
        len: u64,
        segments: Vec<(u64, Vec<u8>)>,
        fail_after_bytes: Option<u64>,
    }

    impl RecordingSink {
        fn new() -> Self {
            Self {
                offset: 0,
                len: 0,
                segments: Vec::new(),
                fail_after_bytes: None,
            }
        }

        fn into_dense_bytes(self) -> Vec<u8> {
            let mut out = vec![0u8; usize::try_from(self.len).unwrap()];
            for (start, data) in self.segments {
                let start = usize::try_from(start).unwrap();
                out[start..start + data.len()].copy_from_slice(&data);
            }
            out
        }

        fn tail_bytes(&self, max_len: usize) -> Vec<u8> {
            let mut combined = Vec::new();
            for (_, data) in &self.segments {
                combined.extend_from_slice(data);
            }
            if combined.len() > max_len {
                combined[combined.len() - max_len..].to_vec()
            } else {
                combined
            }
        }
    }

    impl Write for RecordingSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let Some(limit) = self.fail_after_bytes {
                if self.offset.saturating_add(buf.len() as u64) > limit {
                    return Err(io::Error::other(NativeError::new(
                        NativeErrorCode::Io,
                        "ENOSPC: simulated disk full",
                    )));
                }
            }
            if !buf.is_empty() {
                if let Some((last_start, last_buf)) = self.segments.last_mut() {
                    if *last_start + last_buf.len() as u64 == self.offset {
                        last_buf.extend_from_slice(buf);
                        self.offset += buf.len() as u64;
                        self.len = self.len.max(self.offset);
                        return Ok(buf.len());
                    }
                }
                self.segments.push((self.offset, buf.to_vec()));
                self.offset += buf.len() as u64;
                self.len = self.len.max(self.offset);
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for RecordingSink {
        fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
            let next: i128 = match style {
                SeekFrom::Start(offset) => i128::from(offset),
                SeekFrom::End(delta) => i128::from(self.len) + i128::from(delta),
                SeekFrom::Current(delta) => i128::from(self.offset) + i128::from(delta),
            };
            if next < 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "Negative seek"));
            }
            self.offset = u64::try_from(next)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Seek overflow"))?;
            Ok(self.offset)
        }
    }

    impl SparseZeroFillWrite for RecordingSink {
        fn write_zero_gap(&mut self, len: u64) -> io::Result<()> {
            self.offset = self.offset.checked_add(len).unwrap();
            self.len = self.len.max(self.offset);
            Ok(())
        }
    }

    type SparseSegment = (u64, Vec<u8>);
    type SparseOverride = (u32, u64, Vec<SparseSegment>);

    struct MockHostOpener {
        files: Vec<Vec<u8>>,
        sparse_override: Option<SparseOverride>,
        alias_index: Option<u32>,
        cancel_after_progress: Option<usize>,
        progress_events: Vec<(usize, usize)>,
    }

    impl MockHostOpener {
        fn new(files: Vec<Vec<u8>>) -> Self {
            Self {
                files,
                sparse_override: None,
                alias_index: None,
                cancel_after_progress: None,
                progress_events: Vec::new(),
            }
        }
    }

    impl HostInputOpener for MockHostOpener {
        type Reader = SyntheticSparseReader;

        fn open(&mut self, source: &HostInputRef) -> Result<(Self::Reader, u64)> {
            if self.alias_index == Some(source.source_index) {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::NativeFailure,
                    format!("Output aliases an input file: {}", source.file_name),
                )));
            }
            if let Some((idx, len, ref segments)) = self.sparse_override {
                if idx == source.source_index {
                    return Ok((
                        SyntheticSparseReader {
                            len,
                            pos: 0,
                            segments: segments.clone(),
                        },
                        len,
                    ));
                }
            }
            let bytes = self
                .files
                .get(source.source_index as usize)
                .ok_or_else(|| {
                    Box::new(NativeError::new(
                        NativeErrorCode::InvalidRequest,
                        format!("Missing mock source {}", source.source_index),
                    )) as Box<dyn std::error::Error>
                })?
                .clone();
            let len = bytes.len() as u64;
            Ok((
                SyntheticSparseReader {
                    len,
                    pos: 0,
                    segments: vec![(0, bytes)],
                },
                len,
            ))
        }

        fn check_cancelled(&mut self) -> Result<()> {
            Ok(())
        }

        fn report_progress(&mut self, processed: usize, total: usize) -> Result<()> {
            self.progress_events.push((processed, total));
            if self
                .cancel_after_progress
                .is_some_and(|limit| processed >= limit)
            {
                return Err(Box::new(NativeError::new(
                    NativeErrorCode::Io,
                    "PDF image combine was cancelled",
                )));
            }
            Ok(())
        }
    }

    fn tiny_pgm(gray: u8) -> Vec<u8> {
        vec![
            b'P', b'5', b'\n', b'1', b' ', b'1', b'\n', b'2', b'5', b'5', b'\n', gray,
        ]
    }

    #[test]
    fn read_source_range_crosses_4_gib_boundary_with_exact_bytes() {
        let four_gib: u64 = 1u64 << 32;
        let payload = b"BEFORE-4GIB-BOUNDARY|AFTER-4GIB-BOUNDARY".to_vec();
        let start = four_gib - 20;
        let mut opener = MockHostOpener::new(vec![]);
        opener.sparse_override = Some((0, four_gib + 4096, vec![(start, payload.clone())]));

        let request = serde_json::json!({
            "operation": {
                "kind": "read-source-range",
                "sourceIndex": 0,
                "offset": start,
                "len": payload.len(),
            }
        });
        let result = run_host_request_with(
            request.to_string().as_bytes(),
            RecordingSink::new(),
            &mut opener,
        )
        .unwrap();
        assert_eq!(result, payload);
    }

    #[test]
    fn host_streaming_guards_classic_xref_boundary_and_switches_to_xref_stream() {
        // First measure the base size of a 1-page PDF with a 1-byte filler so we can
        // calibrate the exact 9,999,999,999 vs 10,000,000,000 classic xref boundary.
        let pgm = tiny_pgm(120);
        let run_with_filler = |filler_bytes: u64| -> (HostBuildPdfResponse, Vec<u8>) {
            let mut opener = MockHostOpener::new(vec![pgm.clone()]);
            let request = serde_json::json!({
                "operation": {
                    "kind": "build-pdf",
                    "maxPages": 16,
                    "maxPixels": 80_000_000,
                    "maxOutputBytes": 20_000_000_000u64,
                    "allowLargeOutput": true,
                    "maxInputBytes": 512 * 1024 * 1024,
                    "maxTiffFrames": 250,
                    "maxOpenInputFds": 8,
                    "maxInFlightBytes": 64 * 1024 * 1024,
                    "sparseFiller": {
                        "afterPageSpecs": 0,
                        "byteLength": filler_bytes,
                    },
                    "mode": {
                        "kind": "images",
                        "items": [{ "sourceIndex": 0, "fileName": "p1.pgm" }],
                    }
                }
            });
            let mut sink = RecordingSink::new();
            let raw = run_host_request_with(request.to_string().as_bytes(), &mut sink, &mut opener)
                .unwrap();
            let resp: HostBuildPdfResponse = serde_json::from_slice(&raw).unwrap();
            (resp, sink.tail_bytes(4096))
        };

        // Note: `<< /Length {n} >>` is 10 digits for both 9_999_999_xxx, so start with a
        // 10-digit calibration filler (9_000_000_000) whose startxref is also 10 digits.
        let (probe_resp, _) = run_with_filler(9_000_000_000);
        let overhead = probe_resp.bytes_written - 9_000_000_000;
        let exact_classic_filler = 9_999_999_999u64 - overhead;

        let (lower_resp, lower_tail) = run_with_filler(exact_classic_filler);
        assert_eq!(lower_resp.bytes_written, 9_999_999_999);
        assert!(
            lower_tail.windows(b"xref\n".len()).any(|w| w == b"xref\n"),
            "exact 9,999,999,999 byte PDF must keep classic xref table"
        );
        assert!(
            !lower_tail
                .windows(b"/Type /XRef".len())
                .any(|w| w == b"/Type /XRef"),
            "exact 9,999,999,999 byte PDF must not use xref stream"
        );

        let (upper_resp, upper_tail) = run_with_filler(exact_classic_filler + 1);
        assert!(upper_resp.bytes_written > 9_999_999_999);
        assert!(
            upper_tail
                .windows(b"/Type /XRef".len())
                .any(|w| w == b"/Type /XRef"),
            "1 byte past classic xref guard must emit PDF 1.5 xref stream"
        );
        assert!(
            upper_tail
                .windows(b"/W [1 8 2]".len())
                .any(|w| w == b"/W [1 8 2]"),
            "xref stream must use 8-byte offsets"
        );
    }

    #[test]
    fn host_streaming_enforces_exclusive_page_admission_and_allocation_ceiling() {
        // 128x128 RGB PPM = 49,152 raw pixels, decode+encode estimate > 100 KiB.
        let mut ppm = b"P6\n128 128\n255\n".to_vec();
        ppm.resize(ppm.len() + 128 * 128 * 3, 128);

        let build_req = |max_in_flight: u64, max_exclusive: Option<u64>| {
            serde_json::json!({
                "operation": {
                    "kind": "build-pdf",
                    "maxPages": 16,
                    "maxPixels": 80_000_000,
                    "maxOutputBytes": 16 * 1024 * 1024,
                    "allowLargeOutput": true,
                    "maxInputBytes": 512 * 1024 * 1024,
                    "maxTiffFrames": 250,
                    "maxOpenInputFds": 4,
                    "maxInFlightBytes": max_in_flight,
                    "maxExclusivePageBytes": max_exclusive,
                    "mode": {
                        "kind": "images",
                        "items": [{ "sourceIndex": 0, "fileName": "large.ppm" }],
                    }
                }
            })
        };

        // Below ordinary in-flight share (16 KiB) but below wasm ceiling (16 MiB) -> exclusive admission succeeds!
        let mut opener = MockHostOpener::new(vec![ppm.clone()]);
        let raw = run_host_request_with(
            build_req(16 * 1024, Some(16 * 1024 * 1024))
                .to_string()
                .as_bytes(),
            RecordingSink::new(),
            &mut opener,
        )
        .unwrap();
        let resp: HostBuildPdfResponse = serde_json::from_slice(&raw).unwrap();
        assert_eq!(resp.page_count, 1);
        assert_eq!(resp.exclusive_admissions, 1);
        assert!(resp.peak_in_flight_bytes > 16 * 1024);
        assert!(resp.peak_open_fds <= 2);

        // Above per-instance allocation ceiling -> refused with TooLarge before allocating!
        let mut opener = MockHostOpener::new(vec![ppm]);
        let err = run_host_request_with(
            build_req(16 * 1024, Some(32 * 1024)).to_string().as_bytes(),
            RecordingSink::new(),
            &mut opener,
        )
        .unwrap_err();
        assert_eq!(
            err.downcast_ref::<NativeError>().unwrap().code,
            NativeErrorCode::TooLarge
        );
    }

    #[test]
    fn host_streaming_propagates_late_alias_disk_full_and_cancellation() {
        let pgm = tiny_pgm(200);
        let request = serde_json::json!({
            "operation": {
                "kind": "build-pdf",
                "maxPages": 16,
                "maxPixels": 80_000_000,
                "maxOutputBytes": 16 * 1024 * 1024,
                "allowLargeOutput": false,
                "maxInputBytes": 512 * 1024 * 1024,
                "maxTiffFrames": 250,
                "maxOpenInputFds": 4,
                "maxInFlightBytes": 16 * 1024 * 1024,
                "mode": {
                    "kind": "images",
                    "items": [
                        { "sourceIndex": 0, "fileName": "p1.pgm" },
                        { "sourceIndex": 1, "fileName": "p2.pgm" },
                        { "sourceIndex": 2, "fileName": "p3.pgm" },
                    ],
                }
            }
        });
        let req_bytes = request.to_string().into_bytes();

        // Late alias on input #2
        let mut opener = MockHostOpener::new(vec![pgm.clone(), pgm.clone(), pgm.clone()]);
        opener.alias_index = Some(2);
        let err = run_host_request_with(&req_bytes, RecordingSink::new(), &mut opener).unwrap_err();
        let native = err.downcast_ref::<NativeError>().unwrap();
        assert_eq!(native.code, NativeErrorCode::NativeFailure);
        assert!(native.message.contains("Output aliases an input file"));

        // Disk full mid-write
        let mut opener = MockHostOpener::new(vec![pgm.clone(), pgm.clone(), pgm.clone()]);
        let mut sink = RecordingSink::new();
        sink.fail_after_bytes = Some(128);
        let err = run_host_request_with(&req_bytes, sink, &mut opener).unwrap_err();
        let io_err = err.downcast_ref::<io::Error>().unwrap();
        let inner = io_err
            .get_ref()
            .unwrap()
            .downcast_ref::<NativeError>()
            .unwrap();
        assert_eq!(inner.code, NativeErrorCode::Io);
        assert!(inner.message.contains("ENOSPC"));

        // Cancellation after progress on page 1
        let mut opener = MockHostOpener::new(vec![pgm.clone(), pgm.clone(), pgm]);
        opener.cancel_after_progress = Some(1);
        let err = run_host_request_with(&req_bytes, RecordingSink::new(), &mut opener).unwrap_err();
        assert_eq!(
            err.downcast_ref::<NativeError>().unwrap().code,
            NativeErrorCode::Io
        );
        assert_eq!(opener.progress_events, vec![(1, 3)]);
    }

    #[test]
    fn host_streaming_handles_first_and_late_jpx_pdf_version_with_classic_xref() {
        let jp2 = include_bytes!("../../../tests/fixtures/electron/jp2-rgb-scan.jp2.b64");
        let jp2_decoded = decode_base64_for_test(std::str::from_utf8(jp2).unwrap());
        let pgm = tiny_pgm(64);

        // First JPX -> %PDF-1.5 header
        let mut opener = MockHostOpener::new(vec![jp2_decoded.clone(), pgm.clone()]);
        let req_first = serde_json::json!({
            "operation": {
                "kind": "build-pdf",
                "maxPages": 16,
                "maxPixels": 80_000_000,
                "maxOutputBytes": 16 * 1024 * 1024,
                "allowLargeOutput": false,
                "maxInputBytes": 512 * 1024 * 1024,
                "maxTiffFrames": 250,
                "maxOpenInputFds": 4,
                "maxInFlightBytes": 64 * 1024 * 1024,
                "mode": {
                    "kind": "images",
                    "items": [
                        { "sourceIndex": 0, "fileName": "first.jp2" },
                        { "sourceIndex": 1, "fileName": "second.pgm" },
                    ],
                }
            }
        });
        let mut sink = RecordingSink::new();
        run_host_request_with(req_first.to_string().as_bytes(), &mut sink, &mut opener).unwrap();
        let pdf_first = sink.into_dense_bytes();
        assert!(pdf_first.starts_with(b"%PDF-1.5\n"));
        assert!(pdf_first
            .windows(jp2_decoded.len())
            .any(|w| w == jp2_decoded.as_slice()));

        // Late JPX -> %PDF-1.4 header + /Version /1.5 catalog + updated /Root + classic xref
        let mut opener = MockHostOpener::new(vec![pgm, jp2_decoded.clone()]);
        let req_late = serde_json::json!({
            "operation": {
                "kind": "build-pdf",
                "maxPages": 16,
                "maxPixels": 80_000_000,
                "maxOutputBytes": 16 * 1024 * 1024,
                "allowLargeOutput": false,
                "maxInputBytes": 512 * 1024 * 1024,
                "maxTiffFrames": 250,
                "maxOpenInputFds": 4,
                "maxInFlightBytes": 64 * 1024 * 1024,
                "mode": {
                    "kind": "images",
                    "items": [
                        { "sourceIndex": 0, "fileName": "first.pgm" },
                        { "sourceIndex": 1, "fileName": "late.jp2" },
                    ],
                }
            }
        });
        let mut sink = RecordingSink::new();
        run_host_request_with(req_late.to_string().as_bytes(), &mut sink, &mut opener).unwrap();
        let pdf_late = sink.into_dense_bytes();
        assert!(pdf_late.starts_with(b"%PDF-1.4\n"));
        let text = String::from_utf8_lossy(&pdf_late);
        assert!(text.contains("/Version /1.5"));
        assert!(text.contains("\nxref\n"));
        assert!(!text.contains("/Root 1 0 R"));
        assert!(pdf_late
            .windows(jp2_decoded.len())
            .any(|w| w == jp2_decoded.as_slice()));
    }

    #[test]
    fn host_request_accepts_64bit_policy_limits_above_u32_max() {
        let pbm = b"P4\n8 2\n\xaa\x55".to_vec();
        let mut opener = MockHostOpener::new(vec![pbm]);
        let request = serde_json::json!({
            "operation": {
                "kind": "build-pdf",
                "maxPages": MAX_SAFE_HOST_OFFSET,
                "maxPixels": 80_000_000u64,
                "maxOutputBytes": MAX_SAFE_HOST_OFFSET,
                "allowLargeOutput": true,
                "maxInputBytes": 4_294_967_296u64,
                "maxTiffFrames": 4_294_967_296u64,
                "maxOpenInputFds": 4_294_967_296u64,
                "maxInFlightBytes": 64 * 1024 * 1024,
                "mode": {
                    "kind": "images",
                    "items": [{ "sourceIndex": 0, "fileName": "tiny.pbm" }],
                }
            }
        });
        let mut sink = RecordingSink::new();
        let raw =
            run_host_request_with(request.to_string().as_bytes(), &mut sink, &mut opener).unwrap();
        let resp: HostBuildPdfResponse = serde_json::from_slice(&raw).unwrap();
        assert_eq!(resp.page_count, 1);
        assert!(sink.into_dense_bytes().starts_with(b"%PDF-1.4\n"));
    }

    impl SparseZeroFillWrite for &mut RecordingSink {
        fn write_zero_gap(&mut self, len: u64) -> io::Result<()> {
            (**self).write_zero_gap(len)
        }
    }

    #[test]
    fn host_combine_tiff_and_convert_image_and_probe_netpbm_roundtrip() {
        let mut ppm = b"P6\n4 3\n255\n".to_vec();
        for i in 0..(4 * 3) {
            ppm.extend_from_slice(&[200u8, (i * 15) as u8, 40u8]);
        }
        let pgm = b"P5\n4 2\n255\n\x10\x20\x30\x40\x50\x60\x70\x80".to_vec();
        let pbm = b"P4\n8 2\n\xf0\x0f".to_vec();

        // 1. Multi-page TIFF combine with Deflate + DPI
        let mut opener = MockHostOpener::new(vec![ppm.clone(), pgm.clone()]);
        let mut tiff_sink = RecordingSink::new();
        let tiff_req = serde_json::json!({
            "operation": {
                "kind": "combine-tiff",
                "items": [
                    { "sourceIndex": 0, "fileName": "p1.ppm" },
                    { "sourceIndex": 1, "fileName": "p2.pgm" },
                ],
                "dpi": 300,
                "maxPages": 16,
                "maxPixels": 80_000_000,
                "maxOpenInputFds": 4,
                "maxInFlightBytes": 64 * 1024 * 1024,
            }
        });
        let raw_tiff_resp =
            run_host_request_with(tiff_req.to_string().as_bytes(), &mut tiff_sink, &mut opener)
                .unwrap();
        let tiff_resp: HostBuildPdfResponse = serde_json::from_slice(&raw_tiff_resp).unwrap();
        assert_eq!(tiff_resp.page_count, 2);
        let tiff_bytes = tiff_sink.into_dense_bytes();
        assert_eq!(tiff_bytes.len() as u64, tiff_resp.bytes_written);
        let mut decoder = tiff::decoder::Decoder::new(Cursor::new(&tiff_bytes)).unwrap();
        assert_eq!(decoder.dimensions().unwrap(), (4, 3));
        assert!(decoder.more_images());
        decoder.next_image().unwrap();
        assert_eq!(decoder.dimensions().unwrap(), (4, 2));

        // 2. ConvertImage PNG / JPEG / tiff-single
        for (format, magic) in [
            ("png", &b"\x89PNG\r\n\x1a\n"[..]),
            ("jpeg", &b"\xff\xd8\xff"[..]),
            ("tiff-single", &b"II\x2a\x00"[..]),
        ] {
            let mut opener = MockHostOpener::new(vec![ppm.clone()]);
            let mut sink = RecordingSink::new();
            let req = serde_json::json!({
                "operation": {
                    "kind": "convert-image",
                    "format": format,
                    "sourceIndex": 0,
                    "fileName": "page.ppm",
                    "dpi": 300,
                    "maxPixels": 80_000_000,
                    "maxOpenInputFds": 4,
                    "maxInFlightBytes": 64 * 1024 * 1024,
                }
            });
            let raw =
                run_host_request_with(req.to_string().as_bytes(), &mut sink, &mut opener).unwrap();
            let resp: HostConvertImageResponse = serde_json::from_slice(&raw).unwrap();
            let out = sink.into_dense_bytes();
            assert_eq!(out.len() as u64, resp.bytes_written);
            if format == "tiff-single" {
                assert!(out.starts_with(b"II\x2a\x00") || out.starts_with(b"MM\x00\x2a"));
            } else {
                assert!(out.starts_with(magic), "format {format} magic mismatch");
            }
            assert_eq!((resp.width, resp.height, resp.channels), (4, 3, 3));
        }

        // 2b. S8 regression: 3x2 colorful RGB PPM -> tiff-single returns exact {width: 3, height: 2, channels: 3}
        {
            let mut ppm_3x2 = b"P6\n3 2\n255\n".to_vec();
            for i in 0..(3 * 2) {
                ppm_3x2.extend_from_slice(&[240u8, (i * 35) as u8, 25u8]);
            }
            let mut opener = MockHostOpener::new(vec![ppm_3x2]);
            let mut sink = RecordingSink::new();
            let req = serde_json::json!({
                "operation": {
                    "kind": "convert-image",
                    "format": "tiff-single",
                    "sourceIndex": 0,
                    "fileName": "tiny.ppm",
                    "dpi": 300,
                    "maxPixels": 80_000_000,
                    "maxOpenInputFds": 4,
                    "maxInFlightBytes": 64 * 1024 * 1024,
                }
            });
            let raw =
                run_host_request_with(req.to_string().as_bytes(), &mut sink, &mut opener).unwrap();
            let resp: HostConvertImageResponse = serde_json::from_slice(&raw).unwrap();
            assert_eq!((resp.width, resp.height, resp.channels), (3, 2, 3));
            assert!(resp.bytes_written > 0);
        }

        // 2c. S2 regression: prepare-page rejects multi-frame TIFF so it never buffers all frames in a Vec
        {
            let mut opener = MockHostOpener::new(vec![tiff_bytes.clone()]);
            let req = serde_json::json!({
                "operation": {
                    "kind": "prepare-page",
                    "maxPixels": 80_000_000,
                    "maxInputBytes": 64 * 1024 * 1024,
                    "maxTiffFrames": 250,
                    "maxOpenInputFds": 4,
                    "maxInFlightBytes": 64 * 1024 * 1024,
                    "spec": {
                        "kind": "image",
                        "item": {
                            "sourceIndex": 0,
                            "fileName": "multi.tif",
                            "rotationDegrees": 0,
                        }
                    }
                }
            });
            let err = run_host_request_with(
                req.to_string().as_bytes(),
                RecordingSink::new(),
                &mut opener,
            )
            .expect_err("prepare-page must reject multi-frame TIFF inputs");
            assert!(
                err.to_string().contains("Multi-frame TIFF"),
                "unexpected error: {err}"
            );
        }

        // 3. ProbeNetpbm for P6 and P4
        for (bytes, expected_magic) in [(&ppm, "P6"), (&pbm, "P4")] {
            let mut opener = MockHostOpener::new(vec![bytes.clone()]);
            let req = serde_json::json!({
                "operation": {
                    "kind": "probe-netpbm",
                    "sourceIndex": 0,
                    "maxPixels": 80_000_000,
                }
            });
            let raw = run_host_request_with(
                req.to_string().as_bytes(),
                RecordingSink::new(),
                &mut opener,
            )
            .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&raw).unwrap();
            assert_eq!(value["magic"].as_str(), Some(expected_magic));
        }
    }

    #[test]
    fn host_prepare_page_and_streaming_session_match_single_threaded_build_pdf_byte_for_byte() {
        let mut ppm = b"P6\n16 16\n255\n".to_vec();
        ppm.resize(ppm.len() + 16 * 16 * 3, 180);
        let pbm = {
            let mut buf = b"P4\n16 16\n".to_vec();
            buf.resize(buf.len() + 2 * 16, 0xaa);
            buf
        };
        let pgm = {
            let mut buf = b"P5\n16 16\n255\n".to_vec();
            buf.resize(buf.len() + 16 * 16, 120);
            buf
        };
        let jp2 = decode_base64_for_test(
            std::str::from_utf8(include_bytes!(
                "../../../tests/fixtures/electron/jp2-rgb-scan.jp2.b64"
            ))
            .unwrap(),
        );
        let files = vec![ppm, pbm, pgm, jp2];

        let sources = vec![
            serde_json::json!({ "key": "bg.ppm", "sourceIndex": 0, "fileName": "bg.ppm" }),
            serde_json::json!({ "key": "mask.pbm", "sourceIndex": 1, "fileName": "mask.pbm" }),
            serde_json::json!({ "key": "alpha.pgm", "sourceIndex": 2, "fileName": "alpha.pgm" }),
            serde_json::json!({ "key": "late.jp2", "sourceIndex": 3, "fileName": "late.jp2" }),
        ];
        let lines = vec![
            "mask\t72.0000\t72.0000\tmask.pbm".to_string(),
            "layered-jpeg\t72.0000\t72.0000\t85\tbg.ppm\tmask.pbm".to_string(),
            "layered-color-jpeg\t72.0000\t72.0000\t85\tbg.ppm\tmask.pbm\t10\t20\t30".to_string(),
            "soft-layered-jpeg\t72.0000\t72.0000\t85\tbg.ppm\talpha.pgm".to_string(),
            "layered-jpeg\t72.0000\t72.0000\t85\tbg.ppm\tmask.pbm\t3\t4\t61\t58".to_string(),
            "soft-layered-jpeg\t72.0000\t72.0000\t85\tbg.ppm\talpha.pgm\t3\t4\t61\t58".to_string(),
            "image\t72.0000\t72.0000\tlate.jp2".to_string(),
        ];

        // Baseline single-threaded BuildPdf
        let mut baseline_opener = MockHostOpener::new(files.clone());
        let mut baseline_sink = RecordingSink::new();
        let baseline_req = serde_json::json!({
            "operation": {
                "kind": "build-pdf",
                "maxPages": 16,
                "maxPixels": 80_000_000,
                "maxOutputBytes": 16 * 1024 * 1024,
                "allowLargeOutput": true,
                "maxInputBytes": 512 * 1024 * 1024,
                "maxTiffFrames": 250,
                "maxOpenInputFds": 8,
                "maxInFlightBytes": 64 * 1024 * 1024,
                "provenanceStampHex": "cafebabe",
                "mode": {
                    "kind": "compact-manifest",
                    "sources": sources,
                    "lines": lines,
                }
            }
        });
        run_host_request_with(
            baseline_req.to_string().as_bytes(),
            &mut baseline_sink,
            &mut baseline_opener,
        )
        .unwrap();
        let baseline_pdf = baseline_sink.into_dense_bytes();

        // Prepare each spec independently (simulating parallel worker_threads)
        let mut batches = Vec::new();
        for (idx, line) in lines.iter().enumerate() {
            let mut worker_opener = MockHostOpener::new(files.clone());
            let prep_req = serde_json::json!({
                "operation": {
                    "kind": "prepare-page",
                    "maxPixels": 80_000_000,
                    "maxInputBytes": 512 * 1024 * 1024,
                    "maxTiffFrames": 250,
                    "maxOpenInputFds": 4,
                    "maxInFlightBytes": 64 * 1024 * 1024,
                    "spec": {
                        "kind": "compact-line",
                        "lineNumber": idx + 1,
                        "pageNumber": idx + 1,
                        "sources": sources,
                        "line": line,
                    }
                }
            });
            let batch = run_host_request_with(
                prep_req.to_string().as_bytes(),
                RecordingSink::new(),
                &mut worker_opener,
            )
            .unwrap();
            assert!(batch.starts_with(PREPARED_PAGE_MAGIC));
            batches.push(batch);
        }

        // Existing layers keep their tags and payloads. Placed layers append
        // only their rectangle after those same compressed image bytes.
        let tag_offset = PREPARED_PAGE_MAGIC.len() + 20;
        for (plain, placed, old_tag, new_tag) in [(1, 4, 2, 6), (3, 5, 3, 7)] {
            let original = &batches[plain];
            let positioned = &batches[placed];
            assert_eq!(original[tag_offset], old_tag);
            assert_eq!(positioned[tag_offset], new_tag);
            assert_eq!(positioned.len(), original.len() + 32);
            assert_eq!(
                &positioned[tag_offset + 1..original.len()],
                &original[tag_offset + 1..]
            );
        }

        // Emit in order via HostPdfSession
        let begin_req = HostPdfSessionBeginRequest {
            total_specs: lines.len() as u64,
            max_pages: 16,
            max_output_bytes: 16 * 1024 * 1024,
            allow_large_output: true,
            provenance_stamp_hex: Some("cafebabe".to_string()),
            image_page_width_points: None,
            sparse_filler: None,
        };
        let mut session = HostPdfSession::begin(RecordingSink::new(), &begin_req).unwrap();
        for batch in &batches {
            session.write_prepared_batch(batch).unwrap();
        }
        let (session_sink, summary) = session.finish().unwrap();
        let session_pdf = session_sink.into_dense_bytes();
        assert_eq!(summary.page_count, 7);
        let text = String::from_utf8_lossy(&session_pdf);
        for name in ["Bg5", "FgMask5", "Bg6", "FgSoft6"] {
            assert!(text.contains(&format!(
                "q 61.0000 0 0 58.0000 3.0000 4.0000 cm /{name} Do Q"
            )));
        }
        for name in ["Bg2", "FgMask2", "Bg4", "FgSoft4"] {
            assert!(text.contains(&format!("q 72.0000 0 0 72.0000 0 0 cm /{name} Do Q")));
        }
        assert_eq!(summary.processed_specs, 7);
        assert_eq!(
            session_pdf, baseline_pdf,
            "HostPdfSession output must be byte-for-byte identical to BuildPdf"
        );

        // Prepared pages are another input boundary. Corrupt the height to
        // overflow the MediaBox even though the original manifest was valid.
        for mut batch in batches.into_iter().skip(4).take(2) {
            let height = batch.len() - 8;
            batch[height..].copy_from_slice(&72_f64.to_le_bytes());
            let mut session = HostPdfSession::begin(RecordingSink::new(), &begin_req).unwrap();
            let error = session.write_prepared_batch(&batch).unwrap_err();
            assert!(error
                .to_string()
                .contains("Invalid image placement rectangle"));
        }
    }

    #[test]
    fn decode_prepared_page_batch_ref_borrows_payloads_zero_copy() {
        let batch = encode_prepared_page_batch(
            &[PreparedPage::Image {
                page: ImagePage {
                    width: 4,
                    height: 3,
                    dpi_x: 150,
                    dpi_y: 150,
                    color_space: "DeviceRGB",
                    icc_profile: None,
                    payload: ImagePayload::Jpeg {
                        data: vec![0xFF, 0xD8, 0x01, 0x02, 0xFF, 0xD9],
                    },
                },
                page_size: None,
                placement: None,
                rotation_degrees: 0,
            }],
            PipelineMetrics {
                peak_open_fds: 1,
                peak_in_flight_bytes: 6,
                peak_concurrent_decodes: 0,
                peak_concurrent_prepares: 0,
                exclusive_admissions: 0,
            },
        )
        .unwrap();

        let (pages, metrics) = decode_prepared_page_batch_ref(&batch).unwrap();
        assert_eq!(metrics.peak_open_fds, 1);
        assert_eq!(pages.len(), 1);
        let range = batch.as_ptr_range();
        match &pages[0] {
            PreparedPageRef::Image {
                page:
                    ImagePageRef {
                        payload: ImagePayloadRef::Jpeg { data },
                        ..
                    },
                ..
            } => {
                assert_eq!(*data, &[0xFF, 0xD8, 0x01, 0x02, 0xFF, 0xD9]);
                assert!(
                    range.contains(&data.as_ptr()),
                    "decoded payload must borrow directly from batch_bytes"
                );
            }
            _ => panic!("expected borrowed JPEG image page"),
        }
    }

    #[test]
    fn host_build_pdf_and_session_match_byte_for_byte_with_image_page_width_points() {
        const TARGET_WIDTH: f64 = 595.276;
        let mut wide_ppm = b"P6\n20 10\n255\n".to_vec();
        wide_ppm.resize(wide_ppm.len() + 20 * 10 * 3, 140);
        let mut tall_ppm = b"P6\n10 20\n255\n".to_vec();
        tall_ppm.resize(tall_ppm.len() + 10 * 20 * 3, 90);
        let files = vec![wide_ppm, tall_ppm];

        let items = vec![
            serde_json::json!({ "sourceIndex": 0, "fileName": "wide.ppm", "rotationDegrees": 0 }),
            serde_json::json!({ "sourceIndex": 1, "fileName": "tall.ppm", "rotationDegrees": 90 }),
        ];

        // 1. BuildPdf without imagePageWidthPoints (original boxes)
        let mut unscaled_opener = MockHostOpener::new(files.clone());
        let mut unscaled_sink = RecordingSink::new();
        let unscaled_req = serde_json::json!({
            "operation": {
                "kind": "build-pdf",
                "maxPages": 16,
                "maxPixels": 80_000_000,
                "maxOutputBytes": 16 * 1024 * 1024,
                "allowLargeOutput": true,
                "maxInputBytes": 512 * 1024 * 1024,
                "maxTiffFrames": 250,
                "maxOpenInputFds": 8,
                "maxInFlightBytes": 64 * 1024 * 1024,
                "mode": { "kind": "images", "items": items }
            }
        });
        run_host_request_with(
            unscaled_req.to_string().as_bytes(),
            &mut unscaled_sink,
            &mut unscaled_opener,
        )
        .unwrap();
        let unscaled_pdf = unscaled_sink.into_dense_bytes();
        let unscaled_text = String::from_utf8_lossy(&unscaled_pdf);
        assert!(unscaled_text.contains("/MediaBox [0 0 20.0000 10.0000]"));
        assert!(unscaled_text.contains("/MediaBox [0 0 10.0000 20.0000] /Rotate 90"));

        // 2. BuildPdf with imagePageWidthPoints
        let mut scaled_opener = MockHostOpener::new(files.clone());
        let mut scaled_sink = RecordingSink::new();
        let scaled_req = serde_json::json!({
            "operation": {
                "kind": "build-pdf",
                "maxPages": 16,
                "maxPixels": 80_000_000,
                "maxOutputBytes": 16 * 1024 * 1024,
                "allowLargeOutput": true,
                "maxInputBytes": 512 * 1024 * 1024,
                "maxTiffFrames": 250,
                "maxOpenInputFds": 8,
                "maxInFlightBytes": 64 * 1024 * 1024,
                "imagePageWidthPoints": TARGET_WIDTH,
                "mode": { "kind": "images", "items": items }
            }
        });
        run_host_request_with(
            scaled_req.to_string().as_bytes(),
            &mut scaled_sink,
            &mut scaled_opener,
        )
        .unwrap();
        let scaled_pdf = scaled_sink.into_dense_bytes();
        let scaled_text = String::from_utf8_lossy(&scaled_pdf);
        assert!(scaled_text.contains("/MediaBox [0 0 595.2760 297.6380]"));
        assert!(scaled_text.contains("/MediaBox [0 0 297.6380 595.2760] /Rotate 90"));

        // 3. PreparePage + HostPdfSession::begin with imagePageWidthPoints matches BuildPdf byte-for-byte
        let mut batches = Vec::new();
        for item in &items {
            let mut worker_opener = MockHostOpener::new(files.clone());
            let prep_req = serde_json::json!({
                "operation": {
                    "kind": "prepare-page",
                    "maxPixels": 80_000_000,
                    "maxInputBytes": 512 * 1024 * 1024,
                    "maxTiffFrames": 250,
                    "maxOpenInputFds": 4,
                    "maxInFlightBytes": 64 * 1024 * 1024,
                    "spec": { "kind": "image", "item": item }
                }
            });
            let batch = run_host_request_with(
                prep_req.to_string().as_bytes(),
                RecordingSink::new(),
                &mut worker_opener,
            )
            .unwrap();
            batches.push(batch);
        }

        let begin_req = HostPdfSessionBeginRequest {
            total_specs: items.len() as u64,
            max_pages: 16,
            max_output_bytes: 16 * 1024 * 1024,
            allow_large_output: true,
            provenance_stamp_hex: None,
            image_page_width_points: Some(TARGET_WIDTH),
            sparse_filler: None,
        };
        let mut session = HostPdfSession::begin(RecordingSink::new(), &begin_req).unwrap();
        for batch in &batches {
            session.write_prepared_batch(batch).unwrap();
        }
        let (session_sink, summary) = session.finish().unwrap();
        let session_pdf = session_sink.into_dense_bytes();
        assert_eq!(summary.page_count, 2);
        assert_eq!(session_pdf, scaled_pdf);

        // 4. Invalid imagePageWidthPoints rejected as InvalidRequest on build-pdf and pdf-session-begin
        for bad_width in [0.0, -5.0] {
            let mut bad_opener = MockHostOpener::new(files.clone());
            let bad_req = serde_json::json!({
                "operation": {
                    "kind": "build-pdf",
                    "maxPages": 16,
                    "maxPixels": 80_000_000,
                    "maxOutputBytes": 16 * 1024 * 1024,
                    "allowLargeOutput": true,
                    "maxInputBytes": 512 * 1024 * 1024,
                    "maxTiffFrames": 250,
                    "maxOpenInputFds": 8,
                    "maxInFlightBytes": 64 * 1024 * 1024,
                    "imagePageWidthPoints": bad_width,
                    "mode": { "kind": "images", "items": items }
                }
            });
            let err = run_host_request_with(
                bad_req.to_string().as_bytes(),
                RecordingSink::new(),
                &mut bad_opener,
            )
            .unwrap_err();
            let native = err
                .downcast_ref::<NativeError>()
                .expect("expected NativeError");
            assert_eq!(native.code, NativeErrorCode::InvalidRequest);
        }
        for bad_width in [0.0, -5.0, f64::NAN, f64::INFINITY] {
            let bad_begin = HostPdfSessionBeginRequest {
                total_specs: 1,
                max_pages: 16,
                max_output_bytes: 16 * 1024 * 1024,
                allow_large_output: true,
                provenance_stamp_hex: None,
                image_page_width_points: Some(bad_width),
                sparse_filler: None,
            };
            let err = HostPdfSession::begin(RecordingSink::new(), &bad_begin)
                .err()
                .expect("invalid session width should fail");
            let native = err
                .downcast_ref::<NativeError>()
                .expect("expected NativeError");
            assert_eq!(native.code, NativeErrorCode::InvalidRequest);
        }
    }

    fn decode_base64_for_test(input: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buf = 0u32;
        let mut bits = 0u32;
        for byte in input.bytes() {
            let val = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                b'=' | b'\n' | b'\r' | b' ' | b'\t' => continue,
                other => panic!("invalid base64 byte: {other}"),
            };
            buf = (buf << 6) | u32::from(val);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((buf >> bits) as u8);
            }
        }
        let _ = Cursor::new(&out);
        out
    }
}
