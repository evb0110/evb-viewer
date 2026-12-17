use evb_native_support::NativeErrorCode;
#[cfg(any(
    test,
    all(
        target_family = "wasm",
        target_os = "unknown",
        feature = "standalone-wasm"
    )
))]
use evb_native_support::{wasm_request_allocation::WasmRequestAllocation, NativeErrorEnvelope};
use std::cell::RefCell;
#[cfg(any(
    test,
    all(
        target_family = "wasm",
        target_os = "unknown",
        feature = "standalone-wasm"
    )
))]
use std::slice;

use crate::{
    decrypt_browser_pdf_bytes, get_browser_page_geometry_from_bytes, load_browser_pdf,
    validate_native_mutations, PageMutationBytes, Result, PAGE_OP_WASM_MAX_BUFFER_BYTES,
    PAGE_OP_WASM_MUTATION_HEADER_BYTES,
};
use crate::{print_layout_bytes, PrintOrientation, PrintViewMode};

use crate::wasm_abi::*;

#[cfg(any(
    test,
    all(
        target_family = "wasm",
        target_os = "unknown",
        feature = "standalone-wasm"
    )
))]
const MAX_REQUEST_BYTES: usize = PAGE_OP_WASM_MAX_BUFFER_BYTES;
const DEFAULT_WASM_MUTATION_MODIFIED_AT: &str = "D:19700101000000Z";

thread_local! {
    #[cfg(any(test, all(target_family = "wasm", target_os = "unknown", feature = "standalone-wasm")))]
    pub(crate) static REQUEST_ALLOCATION: WasmRequestAllocation = const { WasmRequestAllocation::new(MAX_REQUEST_BYTES) };
    #[cfg(any(test, all(target_family = "wasm", target_os = "unknown", feature = "standalone-wasm")))]
    static LAST_OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    #[cfg(any(test, all(target_family = "wasm", target_os = "unknown", feature = "standalone-wasm")))]
    static LAST_ERROR: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static CACHED_DOCUMENT: RefCell<Option<(u32, lopdf::Document)>> = const { RefCell::new(None) };
}

#[cfg(all(
    target_family = "wasm",
    target_os = "unknown",
    feature = "standalone-wasm"
))]
#[no_mangle]
pub extern "C" fn evb_wasm_request_allocation_abi_version() -> u32 {
    evb_native_support::wasm_request_allocation::WASM_REQUEST_ALLOCATION_ABI_VERSION
}

#[cfg_attr(target_family = "wasm", no_mangle)]
#[cfg(any(
    test,
    all(
        target_family = "wasm",
        target_os = "unknown",
        feature = "standalone-wasm"
    )
))]
pub extern "C" fn evb_pdf_page_ops_alloc(len: usize) -> *mut u8 {
    REQUEST_ALLOCATION.with(|allocation| allocation.allocate(len))
}

#[cfg_attr(target_family = "wasm", no_mangle)]
#[cfg(any(
    test,
    all(
        target_family = "wasm",
        target_os = "unknown",
        feature = "standalone-wasm"
    )
))]
pub unsafe extern "C" fn evb_pdf_page_ops_free(pointer: *mut u8, byte_length: usize) {
    REQUEST_ALLOCATION.with(|allocation| allocation.free(pointer, byte_length));
}

#[cfg_attr(target_family = "wasm", no_mangle)]
#[cfg(any(
    test,
    all(
        target_family = "wasm",
        target_os = "unknown",
        feature = "standalone-wasm"
    )
))]
pub unsafe extern "C" fn evb_pdf_page_ops_run(
    request_pointer: *const u8,
    request_len: usize,
) -> i32 {
    clear_last_result();
    if request_pointer.is_null() || request_len == 0 || request_len > MAX_REQUEST_BYTES {
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::TooLarge,
            message: "Page-op WASM request exceeds the admission ceiling".to_string(),
        });
        return -1;
    }
    if !REQUEST_ALLOCATION.with(|allocation| allocation.matches(request_pointer, request_len)) {
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::InvalidRequest,
            message: "Page-op WASM request does not match the live allocation".to_string(),
        });
        return -1;
    }
    let request = slice::from_raw_parts(request_pointer, request_len);
    match std::panic::catch_unwind(|| run_request(request)) {
        Ok(Ok(output)) if output.len() <= PAGE_OP_WASM_MAX_BUFFER_BYTES => {
            LAST_OUTPUT.with(|slot| {
                *slot.borrow_mut() = output;
            });
            0
        }
        Ok(Ok(_)) => {
            set_error_envelope(NativeErrorEnvelope {
                code: NativeErrorCode::TooLarge,
                message: "Page-op WASM output exceeds the admission ceiling".to_string(),
            });
            -1
        }
        Ok(Err(error)) => {
            set_error_envelope(NativeErrorEnvelope::from_error(error.as_ref()));
            -1
        }
        Err(_) => {
            set_error_envelope(NativeErrorEnvelope {
                code: NativeErrorCode::Panic,
                message: "Native page operation panicked".to_string(),
            });
            -1
        }
    }
}

#[cfg(any(
    test,
    all(
        target_family = "wasm",
        target_os = "unknown",
        feature = "standalone-wasm"
    )
))]
fn set_last_error(message: &str) {
    LAST_ERROR.with(|slot| {
        *slot.borrow_mut() = message.as_bytes().to_vec();
    });
}

#[cfg(any(
    test,
    all(
        target_family = "wasm",
        target_os = "unknown",
        feature = "standalone-wasm"
    )
))]
fn set_error_envelope(envelope: NativeErrorEnvelope) {
    set_last_error(&envelope.to_json());
}

#[cfg(all(
    target_family = "wasm",
    target_os = "unknown",
    feature = "standalone-wasm"
))]
#[no_mangle]
pub extern "C" fn evb_pdf_page_ops_output_ptr() -> *const u8 {
    LAST_OUTPUT.with(|slot| slot.borrow().as_ptr())
}

#[cfg(all(
    target_family = "wasm",
    target_os = "unknown",
    feature = "standalone-wasm"
))]
#[no_mangle]
pub extern "C" fn evb_pdf_page_ops_output_len() -> usize {
    LAST_OUTPUT.with(|slot| slot.borrow().len())
}

#[cfg(all(
    target_family = "wasm",
    target_os = "unknown",
    feature = "standalone-wasm"
))]
#[no_mangle]
pub extern "C" fn evb_pdf_page_ops_error_ptr() -> *const u8 {
    LAST_ERROR.with(|slot| slot.borrow().as_ptr())
}

#[cfg(all(
    target_family = "wasm",
    target_os = "unknown",
    feature = "standalone-wasm"
))]
#[no_mangle]
pub extern "C" fn evb_pdf_page_ops_error_len() -> usize {
    LAST_ERROR.with(|slot| slot.borrow().len())
}

#[cfg(any(
    test,
    all(
        target_family = "wasm",
        target_os = "unknown",
        feature = "standalone-wasm"
    )
))]
fn clear_last_result() {
    LAST_OUTPUT.with(|slot| *slot.borrow_mut() = Vec::new());
    LAST_ERROR.with(|slot| *slot.borrow_mut() = Vec::new());
}

pub fn run_request(request: &[u8]) -> Result<Vec<u8>> {
    #[cfg(all(
        target_family = "wasm",
        target_os = "unknown",
        feature = "standalone-wasm"
    ))]
    if crate::wasm_host_files::is_file_request(request) {
        return crate::wasm_host_files::run_file_request(request);
    }
    if is_instructed_request(request) {
        return run_instructed_request(parse_instructed_request(request)?);
    }
    let parsed = parse_request(request)?;
    match parsed.operation {
        OP_TEXT_BOX_APPEARANCE => {
            if !parsed.data.is_empty() || !parsed.pages.is_empty() || !parsed.password.is_empty() {
                return Err("Text box appearance takes only its JSON request".into());
            }
            let request = crate::parse_text_box_appearance_request(parsed.insertion_data)?;
            let result = crate::build_text_box_appearance_pdf(request)?;
            let metadata = serde_json::to_vec(&result.metadata)?;
            let mut output = Vec::with_capacity(
                TEXT_BOX_APPEARANCE_HEADER.bytes + result.data.len() + metadata.len(),
            );
            output.resize(TEXT_BOX_APPEARANCE_HEADER.bytes, 0);
            for (offset, value) in [
                (
                    TEXT_BOX_APPEARANCE_HEADER.kind,
                    RESPONSE_TEXT_BOX_APPEARANCE,
                ),
                (
                    TEXT_BOX_APPEARANCE_HEADER.data_length,
                    result.data.len() as u32,
                ),
                (
                    TEXT_BOX_APPEARANCE_HEADER.metadata_length,
                    metadata.len() as u32,
                ),
            ] {
                output[offset..offset + U32_BYTES].copy_from_slice(&value.to_le_bytes());
            }
            output.extend_from_slice(&result.data);
            output.extend_from_slice(&metadata);
            Ok(output)
        }
        OP_GET_PAGE_GEOMETRY => encode_bytes(
            RESPONSE_JSON,
            serde_json::to_vec(&get_browser_page_geometry_from_bytes(
                parsed.data,
                parsed.page_number,
            )?)?,
        ),
        OP_OPEN_DOCUMENT => {
            if parsed.page_number == 0 {
                return Err(crate::domain_error(
                    NativeErrorCode::InvalidRequest,
                    "Cached PDF document handle must be non-zero",
                ));
            }
            let document = load_browser_pdf(parsed.data)?;
            let page_count = crate::page_count(&document);
            CACHED_DOCUMENT.with(|slot| {
                *slot.borrow_mut() = Some((parsed.page_number, document));
            });
            encode_bytes(
                RESPONSE_JSON,
                serde_json::to_vec(&serde_json::json!({
                    "handle": parsed.page_number,
                    "pageCount": page_count,
                }))?,
            )
        }
        OP_CLOSE_DOCUMENT => {
            CACHED_DOCUMENT.with(|slot| {
                let mut guard = slot.borrow_mut();
                if parsed.page_number == 0
                    || guard
                        .as_ref()
                        .is_some_and(|(handle, _)| *handle == parsed.page_number)
                {
                    *guard = None;
                }
            });
            encode_bytes(RESPONSE_JSON, b"{}".to_vec())
        }
        OP_RENDER_SCAN_CLEANUP_RASTER_CACHED => {
            let request: crate::scan_cleanup_pdf::ScanRasterRequest =
                crate::parse_json_sidecar_bytes(parsed.insertion_data, "scan raster request")?;
            let reported = CACHED_DOCUMENT.with(|slot| {
                let guard = slot.borrow();
                let Some((handle, document)) = guard.as_ref() else {
                    return Err(crate::domain_error(
                        NativeErrorCode::InvalidRequest,
                        "Cached PDF document handle is not open",
                    ));
                };
                if *handle != parsed.page_number {
                    return Err(crate::domain_error(
                        NativeErrorCode::InvalidRequest,
                        "Cached PDF document handle is not open",
                    ));
                }
                Ok(
                    match crate::scan_cleanup_pdf::render_scan_cleanup_raster(document, request)? {
                        crate::scan_cleanup_pdf::ScanRaster::Raster {
                            width,
                            height,
                            rgb,
                            compatibility,
                        } => crate::ReportedBytes {
                            data: rgb,
                            page_count: 1,
                            report: serde_json::to_vec(&serde_json::json!({
                                "width": width,
                                "height": height,
                                "compatibility": compatibility,
                            }))?,
                        },
                        crate::scan_cleanup_pdf::ScanRaster::Unsupported(reason) => {
                            crate::ReportedBytes {
                                data: Vec::new(),
                                page_count: 0,
                                report: serde_json::to_vec(
                                    &serde_json::json!({ "unsupported": reason }),
                                )?,
                            }
                        }
                    },
                )
            })?;
            encode_reported(RESPONSE_REPORTED_RASTER, reported)
        }
        OP_DECRYPT => encode_mutation(decrypt_browser_pdf_bytes(parsed.data, parsed.password)?),
        OP_PRINT_LAYOUT => {
            let options = std::str::from_utf8(parsed.insertion_data)
                .map_err(|_| "Print layout options must be UTF-8 text")?;
            let (view_mode, orientation) = options
                .split_once(' ')
                .ok_or("Print layout options need a view mode and an orientation")?;
            encode_reported(
                RESPONSE_REPORTED_PDF,
                print_layout_bytes(
                    parsed.data,
                    Some(&parsed.pages),
                    PrintViewMode::parse(view_mode)?,
                    PrintOrientation::parse(orientation)?,
                )?,
            )
        }
        OP_INSPECT_SCAN_CLEANUP_PDF => encode_bytes(
            RESPONSE_JSON,
            crate::inspect_scan_cleanup_pdf_bytes(parsed.data, &parsed.pages)?,
        ),
        _ => Err(format!(
            "Unsupported browser page-op WASM operation {}",
            parsed.operation
        )
        .into()),
    }
}

/// The writers whose desktop commands take a JSON instructions file. Each
/// reuses its path wrapper's core on the in-memory document, as the path
/// wrapper does for an input below the 512 MiB byte budget. Above that budget
/// desktop reads the input structurally through qpdf and appends a revision;
/// the browser has no qpdf, and its request ceiling keeps every input on the
/// eager path, so that branch has no browser counterpart.
fn run_instructed_request(parsed: ParsedInstructedRequest<'_>) -> Result<Vec<u8>> {
    let ParsedInstructedRequest {
        operation,
        data,
        instructions,
        attachments,
    } = parsed;
    match operation {
        OP_SPLIT_PAGES => encode_reported(
            RESPONSE_REPORTED_PDF,
            crate::split_pages_bytes(data, instructions)?,
        ),
        OP_OVERLAY_TEXT => encode_reported(
            RESPONSE_REPORTED_PDF,
            crate::overlay_text_bytes(data, attachments[0], instructions)?,
        ),
        OP_RECOMPRESS_IMAGES => encode_reported(
            RESPONSE_REPORTED_INCREMENT,
            crate::recompress_images_bytes(data, instructions)?,
        ),
        OP_REPLACE_PAGE_IMAGES => encode_reported(
            RESPONSE_REPORTED_INCREMENT,
            crate::replace_page_images_bytes(data, instructions, &attachments)?,
        ),
        OP_RENDER_SCAN_CLEANUP_RASTER => encode_reported(
            RESPONSE_REPORTED_RASTER,
            crate::render_scan_cleanup_raster_bytes(data, instructions)?,
        ),
        _ => Err(format!("Unsupported page-op WASM instructed operation {operation}").into()),
    }
}

// Stream flat and enveloped requests into the same typed mutation decoder.
// In particular, never buffer recursive bookmarks in serde Value/Content.
struct WasmMutationPayload(crate::NativeMutationsFile, Option<String>);

impl<'de> serde::Deserialize<'de> for WasmMutationPayload {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        use serde::{
            de::{Error, MapAccess, Visitor},
            Deserialize,
        };
        struct PayloadVisitor;
        impl<'de> Visitor<'de> for PayloadVisitor {
            type Value = WasmMutationPayload;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a native mutation object or typed envelope")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut fields = MutationFields {
                    map,
                    pending: None,
                    date: None,
                };
                let first = fields.next_field()?;
                let mutations = if first.as_deref() == Some("mutations") {
                    let mutations: crate::NativeMutationsFile = fields.map.next_value()?;
                    if fields.next_field()?.is_some() {
                        return Err(A::Error::custom(
                            "WASM native mutation envelope contains an unknown field",
                        ));
                    }
                    mutations
                } else {
                    fields.pending = first;
                    crate::NativeMutationsFile::deserialize(
                        serde::de::value::MapAccessDeserializer::new(&mut fields),
                    )?
                };
                Ok(WasmMutationPayload(
                    mutations,
                    fields.date.map(|(_, value)| value),
                ))
            }
        }
        deserializer.deserialize_map(PayloadVisitor)
    }
}

struct MutationFields<A> {
    map: A,
    pending: Option<String>,
    date: Option<(String, String)>,
}

impl<'de, A: serde::de::MapAccess<'de>> MutationFields<A> {
    fn next_field(&mut self) -> std::result::Result<Option<String>, A::Error> {
        use serde::de::Error;
        while let Some(key) = self.map.next_key::<String>()? {
            if key != "modifiedAt" && key != "modified_at" {
                return Ok(Some(key));
            }
            if self
                .date
                .as_ref()
                .is_some_and(|(previous, _)| previous != &key)
            {
                return Err(A::Error::custom(
                    "WASM native mutation payload contains duplicate modified-at keys",
                ));
            }
            self.date = Some((key, self.map.next_value::<String>()?));
        }
        Ok(None)
    }
}

impl<'de, A: serde::de::MapAccess<'de>> serde::de::MapAccess<'de> for &mut MutationFields<A> {
    type Error = A::Error;
    fn next_key_seed<K: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> std::result::Result<Option<K::Value>, Self::Error> {
        let key = match self.pending.take() {
            Some(key) => Some(key),
            None => self.next_field()?,
        };
        key.map(|key| seed.deserialize(serde::de::value::StringDeserializer::<A::Error>::new(key)))
            .transpose()
    }
    fn next_value_seed<V: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        self.map.next_value_seed(seed)
    }
}

pub(crate) fn parse_wasm_mutation_payload(
    payload: &[u8],
) -> Result<(crate::NativeMutationsFile, String)> {
    if payload.len() > crate::MAX_SIDECAR_BYTES {
        return Err(crate::domain_error(
            NativeErrorCode::TooLarge,
            "WASM native mutation payload exceeds the byte admission ceiling",
        ));
    }
    let WasmMutationPayload(mutations, modified_at) =
        evb_native_support::bounded_io::deserialize_json_slice(
            payload,
            "WASM native mutation payload",
        )?;
    let modified_at = modified_at.unwrap_or_else(|| DEFAULT_WASM_MUTATION_MODIFIED_AT.to_string());
    validate_wasm_pdf_date(&modified_at)?;
    Ok((validate_native_mutations(mutations)?, modified_at))
}

fn validate_wasm_pdf_date(value: &str) -> Result<()> {
    let bytes = value.as_bytes();
    let has_valid_prefix =
        bytes.len() >= 16 && &bytes[..2] == b"D:" && bytes[2..16].iter().all(u8::is_ascii_digit);
    let calendar_is_valid = if has_valid_prefix {
        let year = parse_wasm_pdf_date_digits(&bytes[2..6]);
        let month = parse_wasm_pdf_date_digits(&bytes[6..8]);
        let day = parse_wasm_pdf_date_digits(&bytes[8..10]);
        let hour = parse_wasm_pdf_date_digits(&bytes[10..12]);
        let minute = parse_wasm_pdf_date_digits(&bytes[12..14]);
        let second = parse_wasm_pdf_date_digits(&bytes[14..16]);
        match (year, month, day, hour, minute, second) {
            (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) => {
                let days_in_month = match month {
                    1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
                    4 | 6 | 9 | 11 => 30,
                    2 if year % 400 == 0 || (year % 4 == 0 && year % 100 != 0) => 29,
                    2 => 28,
                    _ => 0,
                };
                days_in_month > 0
                    && day >= 1
                    && day <= days_in_month
                    && hour <= 23
                    && minute <= 59
                    && second <= 59
            }
            _ => false,
        }
    } else {
        false
    };
    let suffix_is_valid = match bytes.get(16..) {
        Some([]) | Some(b"Z") => true,
        Some([sign, hour_tens, hour_ones, b'\'', minute_tens, minute_ones, b'\''])
            if (*sign == b'+' || *sign == b'-')
                && hour_tens.is_ascii_digit()
                && hour_ones.is_ascii_digit()
                && minute_tens.is_ascii_digit()
                && minute_ones.is_ascii_digit() =>
        {
            let hour = u32::from(*hour_tens - b'0') * 10 + u32::from(*hour_ones - b'0');
            let minute = u32::from(*minute_tens - b'0') * 10 + u32::from(*minute_ones - b'0');
            hour <= 23 && minute <= 59
        }
        _ => false,
    };
    if !calendar_is_valid || !suffix_is_valid {
        return Err("WASM native mutation modifiedAt is not a valid PDF date".into());
    }
    Ok(())
}

fn parse_wasm_pdf_date_digits(bytes: &[u8]) -> Option<u32> {
    bytes.iter().try_fold(0_u32, |value, byte| {
        byte.is_ascii_digit()
            .then_some(value * 10 + u32::from(*byte - b'0'))
    })
}

fn encode_mutation(result: PageMutationBytes) -> Result<Vec<u8>> {
    encode_mutation_with_limit(result, PAGE_OP_WASM_MAX_BUFFER_BYTES)
}

fn mutation_frame_len(data_len: usize, max_output_bytes: usize) -> Result<usize> {
    let framed_len = PAGE_OP_WASM_MUTATION_HEADER_BYTES
        .checked_add(data_len)
        .ok_or_else(page_op_output_limit)?;
    if framed_len > max_output_bytes {
        return Err(page_op_output_limit());
    }
    Ok(framed_len)
}

fn encode_mutation_with_limit(
    result: PageMutationBytes,
    max_output_bytes: usize,
) -> Result<Vec<u8>> {
    encode_mutation_kind(RESPONSE_MUTATION, result, max_output_bytes)
}

fn encode_mutation_kind(
    kind: u32,
    mut result: PageMutationBytes,
    max_output_bytes: usize,
) -> Result<Vec<u8>> {
    let data_len = u32::try_from(result.data.len()).map_err(|_| page_op_output_limit())?;
    let raw_len = result.data.len();
    let framed_len = mutation_frame_len(raw_len, max_output_bytes)?;
    result
        .data
        .try_reserve_exact(PAGE_OP_WASM_MUTATION_HEADER_BYTES)
        .map_err(|_| page_op_output_limit())?;
    result.data.resize(framed_len, 0);
    result
        .data
        .copy_within(0..raw_len, PAGE_OP_WASM_MUTATION_HEADER_BYTES);
    result.data[MUTATION_HEADER.kind..MUTATION_HEADER.kind + U32_BYTES]
        .copy_from_slice(&kind.to_le_bytes());
    result.data[MUTATION_HEADER.page_count..MUTATION_HEADER.page_count + U32_BYTES]
        .copy_from_slice(&result.page_count.to_le_bytes());
    result.data[MUTATION_HEADER.data_length..MUTATION_HEADER.data_length + U32_BYTES]
        .copy_from_slice(&data_len.to_le_bytes());
    Ok(result.data)
}

fn encode_reported(kind: u32, mut result: crate::ReportedBytes) -> Result<Vec<u8>> {
    let data_len = u32::try_from(result.data.len()).map_err(|_| page_op_output_limit())?;
    let report_len = u32::try_from(result.report.len()).map_err(|_| page_op_output_limit())?;
    let raw_len = result.data.len();
    let framed_len = REPORTED_HEADER
        .bytes
        .checked_add(raw_len)
        .and_then(|length| length.checked_add(result.report.len()))
        .filter(|length| *length <= PAGE_OP_WASM_MAX_BUFFER_BYTES)
        .ok_or_else(page_op_output_limit)?;
    let extra = framed_len - raw_len;
    result
        .data
        .try_reserve_exact(extra)
        .map_err(|_| page_op_output_limit())?;
    result.data.resize(REPORTED_HEADER.bytes + raw_len, 0);
    result.data.copy_within(0..raw_len, REPORTED_HEADER.bytes);
    for (offset, value) in [
        (REPORTED_HEADER.kind, kind),
        (REPORTED_HEADER.page_count, result.page_count),
        (REPORTED_HEADER.data_length, data_len),
        (REPORTED_HEADER.report_length, report_len),
    ] {
        result.data[offset..offset + U32_BYTES].copy_from_slice(&value.to_le_bytes());
    }
    result.data.extend_from_slice(&result.report);
    Ok(result.data)
}

#[cfg(test)]
fn write_u32_le(output: &mut Vec<u8>, value: u32) {
    output.extend_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
fn instructed_request(
    operation: u32,
    data: &[u8],
    instructions: &str,
    attachments: &[&[u8]],
) -> Vec<u8> {
    let mut request = REQUEST_MAGIC.to_vec();
    for value in [
        REQUEST_VERSION_INSTRUCTED,
        operation,
        data.len() as u32,
        instructions.len() as u32,
        attachments.len() as u32,
    ] {
        write_u32_le(&mut request, value);
    }
    request.extend_from_slice(data);
    request.extend_from_slice(instructions.as_bytes());
    for attachment in attachments {
        write_u32_le(&mut request, attachment.len() as u32);
        request.extend_from_slice(attachment);
    }
    request
}

/// `base` with the text layer the file route appends from `page_layers`.
#[cfg(test)]
fn ocr_text_layer_bytes(base: &[u8], instructions: &str, page_layers: &[&[u8]]) -> Result<Vec<u8>> {
    let mut saved = base.to_vec();
    crate::ocr_text_layer_to_source(
        base,
        base.len() as u64,
        instructions.as_bytes(),
        |index| {
            page_layers
                .get(index)
                .map(|page| page.to_vec())
                .ok_or_else(|| {
                    "ocr-text-layer names an OCR page layer the request does not carry".into()
                })
        },
        |revision| {
            saved.extend_from_slice(revision);
            Ok(revision.to_vec())
        },
    )?;
    Ok(saved)
}

#[cfg(test)]
#[path = "tests/wasm_writers.rs"]
mod writer_parity;

#[cfg(test)]
fn write_f64_le(output: &mut Vec<u8>, value: f64) {
    output.extend_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        get_page_annots, pdf_string_to_text, read_annotation_name, ANNOTATION_PARSE_FORMAT,
        ANNOTATION_PARSE_SCHEMA_VERSION,
    };
    use lopdf::{
        dictionary, Document, EncryptionState, EncryptionVersion, Object, Permissions, StringFormat,
    };

    fn request_header(page_count: u32, data_len: u32, insertion_data_len: u32) -> Vec<u8> {
        request_header_with_password(
            OP_GET_PAGE_GEOMETRY,
            page_count,
            data_len,
            insertion_data_len,
            0,
        )
    }

    fn request_header_with_password(
        operation: u32,
        page_count: u32,
        data_len: u32,
        insertion_data_len: u32,
        password_len: u32,
    ) -> Vec<u8> {
        let mut request = Vec::new();
        request.extend_from_slice(REQUEST_MAGIC);
        for value in [REQUEST_VERSION, operation, page_count, 0, 0] {
            write_u32_le(&mut request, value);
        }
        for _ in 0..4 {
            write_f64_le(&mut request, 0.0);
        }
        write_u32_le(&mut request, data_len);
        write_u32_le(&mut request, insertion_data_len);
        write_u32_le(&mut request, password_len);
        request
    }

    fn test_pdf_bytes() -> Vec<u8> {
        let mut document = Document::with_version("1.4");
        let pages_id = document.new_object_id();
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
        });
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).expect("serialize test PDF");
        bytes
    }

    #[test]
    fn merge_keeps_imported_mid_page_bookmark_positions() {
        let mut document = Document::load_mem(&test_pdf_bytes()).unwrap();
        let page_id = *document.get_pages().get(&1).unwrap();
        let outlines_id = document.new_object_id();
        let bookmark_id = document.add_object(dictionary! {
            "Title" => Object::string_literal("Section"),
            "Parent" => outlines_id,
            "Dest" => vec![Object::Reference(page_id), Object::Name(b"FitH".to_vec()), 75.into()],
        });
        document.set_object(
            outlines_id,
            dictionary! {
                "Type" => "Outlines", "First" => bookmark_id, "Last" => bookmark_id, "Count" => 1,
            },
        );
        document.catalog_mut().unwrap().set("Outlines", outlines_id);
        let mut source = Vec::new();
        document.save_to(&mut source).unwrap();
        let sources = [
            crate::SourcePdf::open(source.as_slice(), source.len() as u64).unwrap(),
            crate::SourcePdf::open(source.as_slice(), source.len() as u64).unwrap(),
        ];
        let merged = crate::edit_page_structure(crate::PageStructureEdit::Merge, &sources).unwrap();
        let output = merged.write(&sources, Vec::new()).unwrap();
        let saved = Document::load_mem(&output).unwrap();
        let outlines = saved
            .get_dictionary(
                saved
                    .catalog()
                    .unwrap()
                    .get(b"Outlines")
                    .unwrap()
                    .as_reference()
                    .unwrap(),
            )
            .unwrap();
        let first_id = outlines.get(b"First").unwrap().as_reference().unwrap();
        let first = saved.get_dictionary(first_id).unwrap();
        let second = saved
            .get_dictionary(first.get(b"Next").unwrap().as_reference().unwrap())
            .unwrap();
        for (bookmark, page_number) in [(first, 1), (second, 2)] {
            let dest = bookmark.get(b"Dest").unwrap().as_array().unwrap();
            assert_eq!(
                dest[0].as_reference().unwrap(),
                *saved.get_pages().get(&page_number).unwrap()
            );
            assert_eq!(dest[1].as_name().unwrap(), b"FitH");
            assert_eq!(f64::from(dest[2].as_float().unwrap()), 75.0);
        }
    }

    /// A serialized JSON structured page layer of one line holding `words`, on a 200 x 100 raster.
    fn word_page_layer(words: &str) -> Vec<u8> {
        let words = words
            .split(' ')
            .enumerate()
            .map(|(index, word)| {
                let left = 10 + index as i64 * 60;
                serde_json::json!({
                    "text": word,
                    "bbox": [left, 40, left + 50, 52],
                    "direction": "ltr",
                    "spaceAfter": true,
                })
            })
            .collect::<Vec<_>>();
        serde_json::to_vec(&serde_json::json!({
            "rasterWidthPx": 200,
            "rasterHeightPx": 100,
            "blocks": [{"lines": [{"bbox": [10, 40, 190, 52], "direction": "ltr", "words": words}]}],
        }))
        .unwrap()
    }

    fn ocr_base_pdf() -> Vec<u8> {
        let mut document = Document::load_mem(&test_pdf_bytes()).unwrap();
        let page_id = *document.get_pages().get(&1).unwrap();
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Resources", dictionary! {});
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    fn ocr_text_visibility(saved: &[u8], with_evb_ocr_text: bool) -> serde_json::Value {
        serde_json::from_slice(
            &crate::ocr_text_visibility_from_source(
                saved,
                saved.len() as u64,
                &[1],
                with_evb_ocr_text,
            )
            .unwrap(),
        )
        .unwrap()
    }

    /// Page 1's EVB OCR text, as the visibility report reads it back.
    fn evb_layer_text(saved: &[u8]) -> String {
        let report = ocr_text_visibility(saved, true);
        report["pages"][0]["evbOcrLines"]
            .as_array()
            .map(|lines| {
                lines
                    .iter()
                    .map(|line| line["text"].as_str().unwrap())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }

    #[test]
    fn ocr_text_layer_appends_only_its_revision() {
        let base = ocr_base_pdf();
        let page = word_page_layer("Recognized");
        let saved = ocr_text_layer_bytes(
            &base,
            r#"{"pages":[{"pageNumber":1,"source":0}]}"#,
            &[&page],
        )
        .unwrap();
        assert!(saved.starts_with(&base));
        assert!(!saved[base.len()..].starts_with(b"%PDF"));
        Document::load_mem(&saved).unwrap();
        assert_eq!(evb_layer_text(&saved), "Recognized");
    }

    #[test]
    fn ocr_text_layer_replaces_the_previous_evb_layer() {
        let first = ocr_base_pdf();
        let layer = |base: &[u8], words: &str| {
            let page = word_page_layer(words);
            ocr_text_layer_bytes(base, r#"{"pages":[{"pageNumber":1,"source":0}]}"#, &[&page])
                .unwrap()
        };
        let second = layer(&layer(&first, "Earlier"), "Later");
        assert_eq!(evb_layer_text(&second), "Later");
    }

    #[test]
    fn ocr_text_layer_rejects_bad_sources() {
        let base = ocr_base_pdf();
        let page = word_page_layer("Word");
        let missing = ocr_text_layer_bytes(
            &base,
            r#"{"pages":[{"pageNumber":1,"source":1}]}"#,
            &[&page],
        )
        .unwrap_err();
        assert!(missing.to_string().contains("does not carry"), "{missing}");
        let duplicate = ocr_text_layer_bytes(
            &base,
            r#"{"pages":[{"pageNumber":1,"source":0},{"pageNumber":1,"source":0}]}"#,
            &[&page],
        )
        .unwrap_err();
        assert!(duplicate.to_string().contains("unique"), "{duplicate}");
        let empty_page =
            ocr_text_layer_bytes(&base, r#"{"pages":[{"pageNumber":1,"source":0}]}"#, &[b""])
                .unwrap_err();
        assert!(
            empty_page.to_string().contains("between 1 and"),
            "{empty_page}"
        );
    }

    #[test]
    fn ocr_text_visibility_reports_the_layer_the_writer_added() {
        let base = ocr_base_pdf();
        let page = word_page_layer("Visible");
        let saved = ocr_text_layer_bytes(
            &base,
            r#"{"pages":[{"pageNumber":1,"source":0}]}"#,
            &[&page],
        )
        .unwrap();
        let report = ocr_text_visibility(&saved, true);
        let page = &report["pages"][0];
        assert_eq!(page["pageNumber"], 1);
        assert_eq!(page["evbOcrLayer"], true);
        assert_eq!(page["evbOcrLines"][0]["text"], "Visible");
    }

    fn cached_doc_request(
        operation: u32,
        handle: u32,
        data: &[u8],
        insertion_data: &[u8],
    ) -> Vec<u8> {
        let mut request = Vec::new();
        request.extend_from_slice(REQUEST_MAGIC);
        for value in [REQUEST_VERSION, operation, 0, handle, 0] {
            write_u32_le(&mut request, value);
        }
        for _ in 0..4 {
            write_f64_le(&mut request, 0.0);
        }
        write_u32_le(&mut request, data.len() as u32);
        write_u32_le(&mut request, insertion_data.len() as u32);
        write_u32_le(&mut request, 0);
        request.extend_from_slice(data);
        request.extend_from_slice(insertion_data);
        request
    }

    /// What the file route appends for `payload`, as one PDF.
    pub(super) fn save(
        input: &[u8],
        payload: &[u8],
        original: Option<&[u8]>,
    ) -> crate::Result<crate::NativeMutationBytesResult> {
        let (mut mutations, modified_at) = parse_wasm_mutation_payload(payload)?;
        if let Some(original) = original {
            crate::hydrate_text_box_original_appearances_from_source(
                &mut mutations,
                crate::SourcePdf::open(original, original.len() as u64)?,
            )?;
        }
        crate::append_native_mutations_to_bytes(input, &mutations, &modified_at)
    }

    fn assert_too_large(error: Box<dyn std::error::Error>) {
        assert_eq!(
            error
                .downcast_ref::<evb_native_support::NativeError>()
                .unwrap()
                .code,
            NativeErrorCode::TooLarge
        );
    }

    #[test]
    fn allocator_requires_one_exact_live_pointer_and_length() {
        assert!(evb_pdf_page_ops_alloc(0).is_null());
        assert!(evb_pdf_page_ops_alloc(MAX_REQUEST_BYTES + 1).is_null());
        let pointer = evb_pdf_page_ops_alloc(17);
        assert!(!pointer.is_null());
        assert!(evb_pdf_page_ops_alloc(1).is_null());

        let status = unsafe { evb_pdf_page_ops_run(pointer, 16) };
        assert_eq!(status, -1);
        let envelope = LAST_ERROR.with(|slot| String::from_utf8(slot.borrow().clone()).unwrap());
        assert_eq!(
            envelope,
            r#"{"code":"invalid-request","message":"Page-op WASM request does not match the live allocation"}"#
        );

        unsafe { evb_pdf_page_ops_free(pointer, 16) };
        assert!(evb_pdf_page_ops_alloc(1).is_null());
        unsafe { evb_pdf_page_ops_free(pointer, 17) };
        let next_pointer = evb_pdf_page_ops_alloc(1);
        assert!(!next_pointer.is_null());
        unsafe { evb_pdf_page_ops_free(next_pointer, 1) };
    }

    #[test]
    fn mutation_framing_checks_exact_limits_and_arithmetic_overflow() {
        let framed = encode_mutation_with_limit(
            PageMutationBytes {
                data: vec![1, 2, 3, 4],
                page_count: 2,
            },
            16,
        )
        .unwrap();
        assert_eq!(framed.len(), 16);
        assert_eq!(&framed[0..4], &RESPONSE_MUTATION.to_le_bytes());
        assert_eq!(&framed[4..8], &2u32.to_le_bytes());
        assert_eq!(&framed[8..12], &4u32.to_le_bytes());
        assert_eq!(&framed[12..], &[1, 2, 3, 4]);

        assert_too_large(
            encode_mutation_with_limit(
                PageMutationBytes {
                    data: vec![0; 5],
                    page_count: 1,
                },
                16,
            )
            .unwrap_err(),
        );
        assert_too_large(mutation_frame_len(usize::MAX, usize::MAX).unwrap_err());
    }

    #[test]
    fn document_writer_stops_at_the_output_cap_with_a_typed_error() {
        let mut document = Document::load_mem(&test_pdf_bytes()).unwrap();
        let error = crate::save_document_to_bytes_with_limit(&mut document, 16).unwrap_err();
        assert_too_large(error);
    }

    #[test]
    fn run_rejects_oversized_lengths_before_reading_the_pointer() {
        let dangling = std::ptr::NonNull::<u8>::dangling().as_ptr();
        let status = unsafe { evb_pdf_page_ops_run(dangling, MAX_REQUEST_BYTES + 1) };
        assert_eq!(status, -1);
        let envelope = LAST_ERROR.with(|slot| String::from_utf8(slot.borrow().clone()).unwrap());
        assert_eq!(
            envelope,
            r#"{"code":"too-large","message":"Page-op WASM request exceeds the admission ceiling"}"#
        );
    }

    #[test]
    fn rejects_page_count_that_exceeds_remaining_records_before_reserving() {
        let request = request_header(u32::MAX, 0, 0);

        let error = parse_request(&request)
            .err()
            .expect("oversized page count must fail");

        assert!(error.to_string().contains("Truncated page-op WASM request"));
    }

    #[test]
    fn rejects_combined_record_lengths_that_exceed_remaining_bytes() {
        let mut request = request_header(1, u32::MAX, u32::MAX);
        write_u32_le(&mut request, 1);

        let error = parse_request(&request)
            .err()
            .expect("oversized payload lengths must fail");

        assert!(error.to_string().contains("Truncated page-op WASM request"));
    }

    #[test]
    fn rejects_trailing_bytes_before_allocating_page_records() {
        let mut request = request_header(0, 0, 0);
        request.push(0);

        let error = parse_request(&request)
            .err()
            .expect("trailing bytes must fail");

        assert!(error.to_string().contains("Trailing bytes"));
    }

    #[test]
    fn wasm_native_mutation_crop_and_remove_crop_append_incrementally() {
        let input = test_pdf_bytes();
        let crop_payload = br#"{"modifiedAt":"D:20260831150000Z","mutations":{"pageCrops":[{"pageIndex":0,"top":10,"bottom":5,"left":12,"right":8}]}}"#;
        let cropped = save(&input, crop_payload, None).unwrap();
        assert_eq!(cropped.page_count, 1);
        assert!(cropped.data.starts_with(&input));
        let geometry = get_browser_page_geometry_from_bytes(&cropped.data, 1).unwrap();
        let crop_box = geometry.crop_box.expect("crop box should be set");
        assert_eq!(
            [crop_box.x1, crop_box.y1, crop_box.x2, crop_box.y2],
            [12.0, 5.0, 192.0, 90.0]
        );

        let remove_payload =
            br#"{"modifiedAt":"D:20260831150001Z","mutations":{"pageCropRemovals":[0]}}"#;
        let restored = save(&cropped.data, remove_payload, None).unwrap();
        assert!(restored.data.starts_with(&cropped.data));
        let restored_geometry = get_browser_page_geometry_from_bytes(&restored.data, 1).unwrap();
        assert!(restored_geometry.crop_box.is_none());

        let bad_payload = br#"{"modifiedAt":"D:20260831150002Z","mutations":{"pageCrops":[{"pageIndex":0,"top":-1,"bottom":0,"left":0,"right":0}]}}"#;
        let error = save(&input, bad_payload, None)
            .err()
            .expect("negative margin must fail");
        assert!(
            error.to_string().contains("Invalid top crop margin"),
            "{error}"
        );
    }

    #[test]
    fn cached_document_renders_scan_cleanup_raster_and_evicts_on_close() {
        let input = test_pdf_bytes();
        let open_output = run_request(&cached_doc_request(OP_OPEN_DOCUMENT, 42, &input, &[]))
            .expect("open cached document");
        assert_eq!(read_u32_at(&open_output, 0).unwrap(), RESPONSE_JSON);
        let opened: serde_json::Value = serde_json::from_slice(&open_output[8..]).unwrap();
        assert_eq!(opened["handle"], 42);
        assert_eq!(opened["pageCount"], 1);

        let raster_request =
            br#"{"pageNumber":1,"dpi":150,"renderBox":"cropBox","maxPixels":10000000}"#;
        let render_output = run_request(&cached_doc_request(
            OP_RENDER_SCAN_CLEANUP_RASTER_CACHED,
            42,
            &[],
            raster_request,
        ))
        .expect("render from cached document");
        assert_eq!(
            read_u32_at(&render_output, REPORTED_HEADER.kind).unwrap(),
            RESPONSE_REPORTED_RASTER
        );

        let mismatch_err = run_request(&cached_doc_request(
            OP_RENDER_SCAN_CLEANUP_RASTER_CACHED,
            99,
            &[],
            raster_request,
        ))
        .expect_err("wrong handle must fail");
        assert!(
            mismatch_err
                .to_string()
                .contains("Cached PDF document handle is not open"),
            "{mismatch_err}"
        );

        run_request(&cached_doc_request(OP_CLOSE_DOCUMENT, 42, &[], &[]))
            .expect("close cached document");
        let closed_err = run_request(&cached_doc_request(
            OP_RENDER_SCAN_CLEANUP_RASTER_CACHED,
            42,
            &[],
            raster_request,
        ))
        .expect_err("closed handle must fail");
        assert!(
            closed_err
                .to_string()
                .contains("Cached PDF document handle is not open"),
            "{closed_err}"
        );
    }

    #[test]
    fn annotation_parse_read_by_range_returns_the_jsonl_stream() {
        let input = test_pdf_bytes();
        let output =
            crate::annotation_parse_from_source(&input[..], input.len() as u64, 1 << 20).unwrap();
        let payload = String::from_utf8(output).unwrap();
        let header = payload.lines().next().unwrap();
        let header = serde_json::from_str::<serde_json::Value>(header).unwrap();
        assert_eq!(header["format"], ANNOTATION_PARSE_FORMAT);
        assert_eq!(header["schemaVersion"], ANNOTATION_PARSE_SCHEMA_VERSION);
    }

    #[test]
    fn wasm_native_mutation_save_appends_text_box_and_returns_identity_proof() {
        let input = test_pdf_bytes();
        let payload = br#"{"modifiedAt":"D:20260831150000Z","mutations":{"textBoxes":[{"pageIndex":0,"stableKey":"wasm-text-box","text":"WASM text box","rect":[10,20,100,60],"rotation":0,"fontSize":16,"color":[17,24,39],"author":"Ada Lovelace","createdAt":1780000000000,"modifiedAt":1780000060000}]}}"#;
        let output = save(&input, payload, None).unwrap();
        assert_eq!(output.page_count, 1);
        let saved = output.data.as_slice();
        assert!(saved.len() > input.len());
        assert!(saved.starts_with(&input));
        let loaded = Document::load_mem(saved).expect("reload appended WASM mutation output");
        let page_id = loaded.get_pages().values().next().copied().unwrap();
        let annotation_id = get_page_annots(&loaded, page_id)
            .unwrap()
            .iter()
            .filter_map(|object| object.as_reference().ok())
            .find(|object_id| {
                loaded
                    .get_dictionary(*object_id)
                    .ok()
                    .and_then(read_annotation_name)
                    .as_deref()
                    == Some("wasm-text-box")
            })
            .expect("WASM save should reference the created text box");
        assert_eq!(
            pdf_string_to_text(
                loaded
                    .get_dictionary(annotation_id)
                    .unwrap()
                    .get(b"Contents")
                    .unwrap()
            )
            .as_deref(),
            Some("WASM text box")
        );
        let bindings = serde_json::to_value(&output.identity_bindings).unwrap();
        let bindings = bindings.as_array().unwrap();
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0]["annotationId"], "wasm-text-box");
    }

    #[test]
    fn wasm_inline_png_save_returns_editable_stamp_and_source_identity() {
        use crate::{
            collect_parsed_annotations, sha256_hex, validate_recovery_image,
            PdfAnnotationParseEntry,
        };
        use base64::Engine;
        let input = test_pdf_bytes();
        let png = include_bytes!("../../evb-raster-io/tests/fixtures/rgba8.png");
        let payload = serde_json::to_vec(&serde_json::json!({
            "modifiedAt": "D:20260908120000Z",
            "mutations": { "placedImages": [{
                "pageIndex": 0, "stableKey": "wasm-inline-png", "x": 0.1, "y": 0.1,
                "width": 0.5, "height": 0.5, "mimeType": "image/png",
                "byteLength": png.len(), "sha256": sha256_hex(png),
                "bytesBase64": base64::engine::general_purpose::STANDARD.encode(png)
            }] }
        }))
        .unwrap();
        let output = save(&input, &payload, None).unwrap();
        let document = Document::load_mem(&output.data).unwrap();
        let entries = collect_parsed_annotations(&document, "D:20260908120000Z").unwrap();
        let stamp = entries
            .iter()
            .find_map(|entry| match entry {
                PdfAnnotationParseEntry::Stamp(stamp) => Some(stamp),
                _ => None,
            })
            .expect("portable PNG is editable after save");
        assert_eq!(stamp.image.sha256, sha256_hex(png));
        assert_eq!(stamp.image.byte_length, png.len() as u64);
        validate_recovery_image(&document, &stamp.image).unwrap();
    }

    #[test]
    fn wasm_bookmark_depth_is_admitted_before_materialization() {
        let node = r#"{"title":"Nested","pageIndex":null,"originalDestination":{"sourceTarget":{"num":3,"gen":0},"kind":"Fit","coordinates":[]},"items":["#;
        for depth in [100_000, 64] {
            let flat = format!(
                r#"{{"bookmarks":{{"totalPages":1,"untitledLabel":"Untitled","items":[{}{}]}}}}"#,
                node.repeat(depth),
                "]}".repeat(depth)
            );
            for payload in [
                flat.clone(),
                format!(r#"{{"modifiedAt":"D:20260908120000Z","mutations":{flat}}}"#),
                format!(r#"{{"mutations":{flat},"modified_at":"D:20260908120000Z"}}"#),
            ] {
                let result = parse_wasm_mutation_payload(payload.as_bytes());
                if depth == 64 {
                    assert!(result.is_ok(), "{}", result.err().unwrap());
                } else {
                    let error = result.err().unwrap();
                    let native = error
                        .downcast_ref::<evb_native_support::NativeError>()
                        .unwrap();
                    assert_eq!(native.code, NativeErrorCode::TooLarge);
                    assert!(native.message.contains("64-level admission ceiling"));
                }
            }
        }
    }

    #[test]
    fn wasm_native_mutation_dates_require_valid_calendar_and_timezone_values() {
        for value in [
            "D:20260230000000Z",
            "D:20251301000000Z",
            "D:20261201000000+24'00'",
            "D:20261201000000+00'60'",
            "D:20261201240000Z",
            "D:20261201006000Z",
            "D:20261201000060Z",
        ] {
            assert!(
                validate_wasm_pdf_date(value).is_err(),
                "calendar-invalid PDF date should be rejected: {value}"
            );
        }
        for value in [
            "D:20260228000000Z",
            "D:20240229000000+23'59'",
            "D:20261201000000",
        ] {
            validate_wasm_pdf_date(value).expect("valid PDF date should be accepted");
        }
    }

    #[test]
    fn rejects_a_password_above_the_frame_ceiling() {
        let mut request =
            request_header_with_password(OP_DECRYPT, 0, 0, 0, (MAX_WASM_PASSWORD_BYTES + 1) as u32);
        request.extend(std::iter::repeat_n(0u8, MAX_WASM_PASSWORD_BYTES + 1));

        let error = parse_request(&request)
            .err()
            .expect("oversized password must fail");

        assert!(error.to_string().contains("password exceeds"));
    }

    #[test]
    fn rejects_a_v1_request_frame() {
        let mut request = request_header(0, 0, 0);
        // A version-1 frame predates the trailing password length; restore the
        // old version byte to prove it is refused.
        request[4..8].copy_from_slice(&1u32.to_le_bytes());

        let error = parse_request(&request)
            .err()
            .expect("version 1 frames must be rejected");

        assert!(error
            .to_string()
            .contains("Unsupported page-op WASM request version: 1"));
    }

    fn encrypt_fixture_bytes(password: &str) -> Vec<u8> {
        encrypt_fixture_bytes_with_page_count(password, 1)
    }

    fn encrypt_fixture_bytes_with_page_count(password: &str, page_count: usize) -> Vec<u8> {
        let mut document = Document::with_version("1.5");
        document.trailer.set(
            "ID",
            Object::Array(vec![
                Object::String((1u8..=16).collect(), StringFormat::Literal),
                Object::String(((1..=16u8).rev()).collect(), StringFormat::Literal),
            ]),
        );
        let pages_id = document.new_object_id();
        let page_ids = (0..page_count)
            .map(|_| {
                document.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
                })
            })
            .collect::<Vec<_>>();
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.into_iter().map(Object::Reference).collect::<Vec<_>>(),
                "Count" => page_count as i64,
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        let encryption_state = EncryptionState::try_from(EncryptionVersion::V2 {
            document: &document,
            owner_password: "test-owner",
            user_password: password,
            key_length: 128,
            permissions: Permissions::all(),
        })
        .expect("build encryption state");
        document
            .encrypt(&encryption_state)
            .expect("encrypt fixture");
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).expect("serialize fixture");
        bytes
    }

    fn decrypt_request(data: &[u8], password: &str) -> Vec<u8> {
        let mut request = request_header_with_password(
            OP_DECRYPT,
            0,
            data.len() as u32,
            0,
            password.len() as u32,
        );
        request.extend_from_slice(data);
        request.extend_from_slice(password.as_bytes());
        request
    }

    #[test]
    fn wasm_decrypt_rewrites_a_user_password_file() {
        let encrypted = encrypt_fixture_bytes("frame-secret");
        let request = decrypt_request(&encrypted, "frame-secret");

        let output = run_request(&request).expect("decrypt with the user password");

        let page_count = u32::from_le_bytes(output[4..8].try_into().unwrap());
        assert_eq!(page_count, 1);
        let data_len = u32::from_le_bytes(output[8..12].try_into().unwrap()) as usize;
        assert_eq!(output.len(), 12 + data_len);
        let decrypted =
            Document::load_mem_with_options(&output[12..], lopdf::LoadOptions::default())
                .expect("reload decrypted bytes");
        assert!(!decrypted.was_encrypted());
        assert!(!decrypted.is_encrypted());
    }

    #[test]
    fn wasm_decrypt_reports_the_actual_page_count_for_a_multi_page_file() {
        let encrypted = encrypt_fixture_bytes_with_page_count("frame-secret", 3);
        let request = decrypt_request(&encrypted, "frame-secret");

        let output = run_request(&request).expect("decrypt a multi-page PDF");

        let page_count = u32::from_le_bytes(output[4..8].try_into().unwrap());
        assert_eq!(page_count, 3);
        let decrypted =
            Document::load_mem_with_options(&output[12..], lopdf::LoadOptions::default())
                .expect("reload decrypted bytes");
        assert_eq!(decrypted.get_pages().len(), 3);
    }

    #[test]
    fn wasm_decrypt_reports_needs_password_for_a_wrong_password() {
        let encrypted = encrypt_fixture_bytes("frame-secret");
        let request = decrypt_request(&encrypted, "wrong");

        let error = run_request(&request).expect_err("wrong password must fail");

        assert_eq!(
            error
                .downcast_ref::<evb_native_support::NativeError>()
                .expect("typed native error")
                .code,
            NativeErrorCode::NeedsPassword
        );
    }

    #[test]
    fn wasm_decrypt_returns_the_input_unchanged_when_not_encrypted() {
        let plaintext = test_pdf_bytes();
        let request = decrypt_request(&plaintext, "");

        let output = run_request(&request).expect("decrypt of a plaintext file");

        let page_count = u32::from_le_bytes(output[4..8].try_into().unwrap());
        assert_eq!(page_count, 0);
        assert_eq!(&output[12..], &plaintext[..]);
    }

    #[test]
    fn wasm_decrypt_reports_unsupported_filter_for_a_public_key_handler() {
        let mut document = Document::with_version("1.5");
        document.trailer.set(
            "ID",
            Object::Array(vec![
                Object::String((1u8..=16).collect(), StringFormat::Literal),
                Object::String(((1..=16u8).rev()).collect(), StringFormat::Literal),
            ]),
        );
        let pages_id = document.new_object_id();
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
        });
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        let encrypt_dict = dictionary! {
            "Filter" => "Adobe.PubSec",
            "V" => 4,
            "R" => 4,
            "O" => Object::String(vec![0u8; 32], StringFormat::Literal),
            "U" => Object::String(vec![0u8; 32], StringFormat::Literal),
            "P" => -1,
        };
        let encrypt_id = document.add_object(encrypt_dict);
        document
            .trailer
            .set("Encrypt", Object::Reference(encrypt_id));
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).expect("serialize fixture");

        let request = decrypt_request(&bytes, "");
        let error = run_request(&request).expect_err("public-key handler must fail");

        assert_eq!(
            error
                .downcast_ref::<evb_native_support::NativeError>()
                .expect("typed native error")
                .code,
            NativeErrorCode::UnsupportedFilter
        );
    }
}

#[cfg(test)]
mod text_box_appearance_tests {
    use super::*;
    use crate::PdfObjectSource;
    use lopdf::{dictionary, Document, Object, Stream};

    fn request(operation: u32, payload: &[u8]) -> Vec<u8> {
        let mut request = vec![0; REQUEST_HEADER.bytes];
        request[..4].copy_from_slice(REQUEST_MAGIC);
        for (offset, value) in [
            (REQUEST_HEADER.version, REQUEST_VERSION),
            (REQUEST_HEADER.operation, operation),
            (REQUEST_HEADER.insertion_data_length, payload.len() as u32),
        ] {
            request[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        request.extend_from_slice(payload);
        request
    }

    #[test]
    fn wasm_appearance_has_no_source_pdf_and_returns_a_reopenable_pdf_and_fit() {
        let payload = br#"{"page":{"view":[0,0,200,100],"rotation":0,"userUnit":1},"textBoxes":[{"textBox":{"pageIndex":0,"stableKey":"wasm-appearance","text":"Small office","rect":[10,10,35,30],"rotation":0,"fontSize":18,"color":[17,24,39]},"source":{"version":1,"rawRD":[1,2,7,12],"borderWidth":0,"staleFill":false}}]}"#;
        let output = run_request(&request(OP_TEXT_BOX_APPEARANCE, payload)).unwrap();
        assert_eq!(
            read_u32_at(&output, TEXT_BOX_APPEARANCE_HEADER.kind).unwrap(),
            RESPONSE_TEXT_BOX_APPEARANCE
        );
        let data_len =
            read_u32_at(&output, TEXT_BOX_APPEARANCE_HEADER.data_length).unwrap() as usize;
        let metadata_len =
            read_u32_at(&output, TEXT_BOX_APPEARANCE_HEADER.metadata_length).unwrap() as usize;
        assert_eq!(
            output.len(),
            TEXT_BOX_APPEARANCE_HEADER.bytes + data_len + metadata_len
        );
        let metadata: serde_json::Value =
            serde_json::from_slice(&output[TEXT_BOX_APPEARANCE_HEADER.bytes + data_len..]).unwrap();
        assert!(metadata["textBoxes"][0]["fittedFontSize"].as_f64().unwrap() < 18.0);
        assert_eq!(
            metadata["textBoxes"][0]["textBounds"],
            serde_json::json!([11.0, 12.0, 28.0, 18.0])
        );
        let document = Document::load_mem(
            &output[TEXT_BOX_APPEARANCE_HEADER.bytes..TEXT_BOX_APPEARANCE_HEADER.bytes + data_len],
        )
        .unwrap();
        let annotations = crate::collect_parsed_annotations(&document, "").unwrap();
        assert!(
            matches!(&annotations[0], crate::PdfAnnotationParseEntry::TextBox(value) if value.text == "Small office")
        );
    }

    #[test]
    fn save_restores_original_resources_read_by_range_from_its_source() {
        let mut source = Document::with_version("1.7");
        let pages = source.new_object_id();
        let page = source.new_object_id();
        let appearance = source.add_object(Stream::new(dictionary! {"Type" => "XObject", "Subtype" => "Form", "BBox" => vec![10.into(),20.into(),150.into(),70.into()]}, b"q 0.5 g 10 20 140 50 re f Q".to_vec()));
        let root = source.add_object(dictionary! {"Type" => "Annot", "Subtype" => "FreeText", "Rect" => vec![10.into(),20.into(),150.into(),70.into()], "Contents" => Object::string_literal("Original"), "DA" => Object::string_literal("/Helv 18 Tf 0 0 0 rg"), "AP" => dictionary! {"N" => appearance}, "NM" => Object::string_literal("source"), "P" => page});
        source.set_object(page, dictionary! {"Type" => "Page", "Parent" => pages, "MediaBox" => vec![0.into(),0.into(),200.into(),100.into()], "Annots" => vec![Object::Reference(root)]});
        source.set_object(
            pages,
            dictionary! {"Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1},
        );
        let catalog = source.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages});
        source.trailer.set("Root", catalog);
        let mut original = Vec::new();
        source.save_to(&mut original).unwrap();
        let mut current = source.clone();
        current
            .get_dictionary_mut(root)
            .unwrap()
            .set("Contents", Object::string_literal("Edited"));
        let mut current_bytes = Vec::new();
        current.save_to(&mut current_bytes).unwrap();
        let payload = serde_json::to_vec(&serde_json::json!({"modifiedAt":"D:20261016000000Z","mutations":{"textBoxes":[{"pageIndex":0,"stableKey":"source","annotationId":format!("{}R",root.0),"text":"Original","rect":[10,20,150,70],"rotation":0,"fontSize":18,"color":[0,0,0],"originalAppearance":{"sourceAnnotationId":format!("{}R",root.0)}}]}})).unwrap();
        let output = super::tests::save(&current_bytes, &payload, Some(&original)).unwrap();
        let saved = Document::load_mem(&output.data).unwrap();
        let dict = saved.get_dictionary(root).unwrap();
        assert_eq!(
            crate::pdf_string_to_text(dict.get(b"Contents").unwrap()).unwrap(),
            "Original"
        );
        let normal = saved
            .resolved(
                saved
                    .resolved(dict.get(b"AP").unwrap())
                    .unwrap()
                    .as_dict()
                    .unwrap()
                    .get(b"N")
                    .unwrap(),
            )
            .unwrap()
            .as_stream()
            .unwrap();
        assert_eq!(
            normal.content,
            source
                .get_object(appearance)
                .unwrap()
                .as_stream()
                .unwrap()
                .content
        );
        assert!(super::tests::save(&current_bytes, &payload, None).is_err());
    }
}
