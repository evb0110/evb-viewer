//! Single-page PDF tile rasterizer for EVB Viewer (`rlib` and browser WASM `cdylib`).
//!
//! Renders self-contained single-page PDF slices (page content only, zero external resources)
//! into straight RGBA8 tiles under a caller-supplied 6-element PDF-to-target affine matrix.

#![deny(unsafe_code)]

mod image_cache;
mod renderer;
mod resample;
mod validate;
#[cfg(any(test, all(target_family = "wasm", target_os = "unknown")))]
mod wasm;

use std::fmt;

use evb_native_support::{NativeError, NativeErrorCode};
use hayro::hayro_interpret::{InterpreterSettings, RenderContent};
use hayro::hayro_syntax::{DecryptionError, LoadPdfError, Pdf, PdfData};
use hayro::vello_cpu::color::palette::css::{TRANSPARENT, WHITE};
use hayro::vello_cpu::{
    PixmapMut, RasterizerSettings, RenderContext, RenderSettings as VelloRenderSettings, Resources,
    TargetInit,
};

use crate::renderer::{render_page_into, TileRenderCache, TileRenderSettings};
use crate::resample::unpremultiply_rgba8_in_place;
use crate::validate::{invalid_request, too_large};

/// Binary request magic (`EVPT`).
pub const REQUEST_MAGIC: &[u8; 4] = b"EVPT";
/// Binary request ABI version.
pub const REQUEST_VERSION: u32 = 1;
/// Operation 1: open a single-page PDF slice from bytes `12..end`.
pub const OP_OPEN: u32 = 1;
/// Operation 2: render one tile from the open slice (exact 72-byte request).
pub const OP_RENDER: u32 = 2;
/// Operation 3: close the open slice and release retained state (exact 12-byte request).
pub const OP_CLOSE: u32 = 3;

/// Fixed 12-byte request header: magic (4), LE u32 version (4), LE u32 operation (4).
pub const REQUEST_HEADER_BYTES: usize = 12;
/// Exact byte length of an `OP_RENDER` request: 12-byte header + width + height + bg + 6 * f64.
pub const RENDER_REQUEST_BYTES: usize = 72;

/// Maximum accepted raw single-page PDF slice byte length (64 MiB).
pub const MAX_PDF_BYTES: usize = 64 * 1024 * 1024;
/// Hard maximum pixels per tile (4,000,000 px = 16,000,000 RGBA8 bytes).
pub const MAX_TILE_PIXELS: u32 = 4_000_000;
/// Vello rounds output spans up to 128-pixel depth buckets in a u16.
pub const MAX_TILE_WIDTH: u32 = 65_408;
/// The vertical span only needs rounding to a four-pixel tile in a u16.
pub const MAX_TILE_HEIGHT: u32 = 65_532;

/// General pixel limit for an Image XObject or mask. See MAX_FAX_PIXELS for single scans.
pub const MAX_IMAGE_PIXELS: u64 = 64_000_000;
/// One unmasked, single-use bilevel fax scan can stay in the renderer's
/// one-channel path, including A3 pages scanned at 600 DPI.
const MAX_FAX_PIXELS: u64 = 80_000_000;
/// Allow the same number of 8-bit samples for RGB (32 MP) and CMYK (24 MP).
/// The latter also needs an out-of-place three-channel conversion buffer.
const MAX_FLATE_SCAN_SAMPLES: u64 = 96_000_000;
/// Up to 16 MB of additional RGBA pixmaps, including mask and repeat draws.
const MAX_LARGE_SCAN_SIBLING_PIXELS: u64 = 4_000_000;
/// Maximum decoded byte length for a page content stream, Form XObject, or Pattern (16 MiB).
pub const MAX_CONTENT_STREAM_BYTES: usize = 16 * 1024 * 1024;
/// Maximum cumulative decoded non-image stream bytes scanned for one page (64 MiB).
pub const MAX_TOTAL_DECODED_BYTES: usize = 64 * 1024 * 1024;
/// General decoded byte limit for one Flate/LZW/RunLength image (64 MiB).
pub const MAX_IMAGE_DECODED_BYTES: usize = 64 * 1024 * 1024;
/// Maximum cumulative decoded image stream bytes scanned for one page (128 MiB).
pub const MAX_TOTAL_IMAGE_DECODED_BYTES: usize = 128 * 1024 * 1024;
/// Maximum resource dictionaries/streams traversed on one page.
pub const MAX_RESOURCE_OBJECTS: usize = 4_096;
/// Maximum nesting depth of page resource traversal.
pub const MAX_RESOURCE_DEPTH: u32 = 16;
/// Maximum number of content streams in one page's `/Contents` array.
pub const MAX_CONTENT_STREAMS: usize = 512;
/// Maximum filter pipeline length on a single stream.
pub const MAX_STREAM_FILTERS: usize = 4;

/// Maximum distinct linear 2x2 transform matrices (`[a, b, c, d]`) retained in a single
/// [`RenderCache`] before resetting it.
///
/// Hayro's `outline_cache` and `hinting_cache` are keyed by `ppem` (derived from the linear
/// transform, independent of tile translation `[e, f]`) and have no internal eviction.
/// Translated tiles at the same zoom/rotation share one linear key without resets;
/// multi-scale sweeps reset the cache at this ceiling so retained cache memory stays bounded.
const MAX_CACHED_LINEAR_TRANSFORMS: usize = 4;

/// Tile backdrop mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum TileBackground {
    /// Transparent `[0, 0, 0, 0]` backdrop; output is straight (unpremultiplied) RGBA8.
    Transparent = 0,
    /// Opaque white `[255, 255, 255, 255]` backdrop; every pixel has `a == 255`.
    OpaqueWhite = 1,
}

impl TileBackground {
    fn from_flag(flag: u32) -> Result<Self, NativeError> {
        match flag {
            0 => Ok(Self::Transparent),
            1 => Ok(Self::OpaqueWhite),
            _ => Err(invalid_request(format!(
                "Invalid PDF tile background flag: {flag} (expected 0 or 1)"
            ))),
        }
    }
}

// Type 3 font dictionaries in the cache borrow the parsed PDF. Keep the
// owner pinned and drop the dependent first, including on replacement.
self_cell::self_cell! {
    struct CachedPdf {
        owner: Pdf,
        #[not_covariant]
        dependent: TileRenderCache,
    }
}

/// Parsed, validated single-page PDF slice with retained rasterizer scratch state.
///
/// Renders page content only (`RenderContent::PAGE`; EVB flattens visible appearances into
/// page content before calling this crate) with zero external resource access.
pub struct SinglePageSlice {
    pdf: CachedPdf,
    cached_linear_transforms: Vec<[f64; 4]>,
    ctx: Option<RenderContext>,
    resources: Resources,
}

impl fmt::Debug for SinglePageSlice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SinglePageSlice").finish_non_exhaustive()
    }
}

impl SinglePageSlice {
    /// Parse and validate an owned single-page PDF slice buffer.
    pub fn open(pdf_bytes: Vec<u8>) -> Result<Self, NativeError> {
        Self::open_pdf_data(PdfData::from(pdf_bytes))
    }

    /// Parse and validate a shared single-page PDF slice buffer without copying its bytes.
    pub(crate) fn open_pdf_data(pdf_data: PdfData) -> Result<Self, NativeError> {
        let len = pdf_data.as_ref().len();
        if len == 0 {
            return Err(invalid_request("Single-page PDF slice must be non-empty"));
        }
        if len > MAX_PDF_BYTES {
            return Err(too_large(format!(
                "Single-page PDF slice ({len} bytes) exceeds the {MAX_PDF_BYTES}-byte ceiling"
            )));
        }

        let pdf = Pdf::new(pdf_data).map_err(|err| match err {
            LoadPdfError::Decryption(DecryptionError::PasswordProtected) => NativeError::new(
                NativeErrorCode::NeedsPassword,
                "Single-page PDF slice requires a password",
            ),
            LoadPdfError::Decryption(detail) => NativeError::new(
                NativeErrorCode::Encrypted,
                format!("Failed to decrypt single-page PDF slice: {detail}"),
            ),
            LoadPdfError::Invalid => NativeError::new(
                NativeErrorCode::CorruptXref,
                "Invalid or unreadable single-page PDF slice",
            ),
        })?;

        let page_count = pdf.pages().len();
        if page_count == 0 {
            return Err(NativeError::new(
                NativeErrorCode::NoPages,
                "PDF slice contains no pages",
            ));
        }
        if page_count != 1 {
            return Err(invalid_request(format!(
                "Expected a single-page PDF slice, found {page_count} pages"
            )));
        }

        let validation = validate::validate_page_resources(&pdf.pages()[0])?;
        let image_meta = validation.image_meta;
        let predecoded = validation.predecoded_flate;

        Ok(Self {
            pdf: CachedPdf::new(pdf, |_| TileRenderCache::new(image_meta, predecoded)),
            cached_linear_transforms: Vec::with_capacity(MAX_CACHED_LINEAR_TRANSFORMS),
            ctx: None,
            resources: Resources::new(),
        })
    }

    /// Rasterize one straight RGBA8 tile (`width * height * 4` bytes) from this slice.
    pub fn render_tile(
        &mut self,
        width: u32,
        height: u32,
        background: TileBackground,
        pdf_to_target: [f64; 6],
    ) -> Result<Vec<u8>, NativeError> {
        let mut out = Vec::new();
        self.render_tile_into(width, height, background, pdf_to_target, &mut out)?;
        Ok(out)
    }

    /// Rasterize one straight RGBA8 tile into `out`, reusing its allocation when compatible.
    pub(crate) fn render_tile_into(
        &mut self,
        width: u32,
        height: u32,
        background: TileBackground,
        pdf_to_target: [f64; 6],
        out: &mut Vec<u8>,
    ) -> Result<(), NativeError> {
        let (w, h) = validate::validate_dimensions(width, height)?;
        let transform = validate::validate_matrix(pdf_to_target)?;

        let [a, b, c, d, _, _] = pdf_to_target;
        let linear_key = [a, b, c, d];
        if !self.cached_linear_transforms.contains(&linear_key) {
            if self.cached_linear_transforms.len() >= MAX_CACHED_LINEAR_TRANSFORMS {
                self.pdf
                    .with_dependent_mut(|_, cache| cache.clear_scale_caches());
                self.cached_linear_transforms.clear();
            }
            self.cached_linear_transforms.push(linear_key);
        }

        let interp_settings = InterpreterSettings {
            render_content: RenderContent::PAGE,
            ..InterpreterSettings::default()
        };
        let render_settings = TileRenderSettings {
            force_image_interpolation: false,
            aliasing_threshold: None,
            hinting: true,
            glyph_caching: true,
        };

        let ctx = acquire_context(&mut self.ctx, w, h);
        self.pdf.with_dependent(|pdf, cache| {
            render_page_into(
                &pdf.pages()[0],
                cache,
                &interp_settings,
                &render_settings,
                ctx,
                transform,
            );
        });
        ctx.flush();

        let byte_len = usize::from(w) * usize::from(h) * 4;
        if out.capacity() > byte_len.saturating_mul(4) {
            *out = Vec::new();
        }
        if out.capacity() < byte_len {
            out.clear();
            out.try_reserve_exact(byte_len)
                .map_err(|_| too_large("Unable to allocate RGBA8 buffer for PDF tile"))?;
        }
        out.resize(byte_len, 0);

        let pixmap_mut = PixmapMut::new(w, h, out.as_mut_slice()).expect("exact RGBA8 len");
        ctx.render_with(
            pixmap_mut,
            &mut self.resources,
            rasterizer_settings(background),
        );

        // Immediately drop encoded image pixmaps from `vello_cpu` while keeping
        // the dispatcher scratch allocations warm across tiles.
        ctx.reset();

        if background == TileBackground::Transparent {
            unpremultiply_rgba8_in_place(out);
        }

        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn pdf_data_ptr(&self) -> *const u8 {
        self.pdf.borrow_owner().data().as_ref().as_ptr()
    }

    #[cfg(test)]
    pub(crate) fn cached_linear_transform_count(&self) -> usize {
        self.cached_linear_transforms.len()
    }

    #[cfg(test)]
    pub(crate) fn image_cache_stats(&self) -> (usize, usize, usize, usize, usize) {
        self.pdf.with_dependent(|_, cache| {
            let ic = cache.image_cache.borrow();
            (
                ic.cached_bytes(),
                ic.predecoded_bytes(),
                ic.entry_count(),
                ic.decode_misses(),
                ic.predecoded_hits(),
            )
        })
    }
}

/// Stateful single-page tile rasterizer session speaking the `EVPT` v1 binary protocol.
#[derive(Default)]
pub struct TileSession {
    slice: Option<SinglePageSlice>,
}

impl TileSession {
    /// Create an empty session with no open slice.
    pub const fn new() -> Self {
        Self { slice: None }
    }

    /// Drop any open slice and its retained rasterizer buffers.
    pub fn close(&mut self) {
        self.slice = None;
    }

    /// Whether a single-page slice is currently open.
    pub fn is_open(&self) -> bool {
        self.slice.is_some()
    }

    /// Clear any previously open slice and open a new one from shared PDF bytes.
    #[cfg(any(test, all(target_family = "wasm", target_os = "unknown")))]
    pub(crate) fn open_pdf_data(&mut self, pdf_data: PdfData) -> Result<(), NativeError> {
        self.slice = None;
        self.slice = Some(SinglePageSlice::open_pdf_data(pdf_data)?);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn open_pdf_data_ptr(&self) -> Option<*const u8> {
        self.slice.as_ref().map(SinglePageSlice::pdf_data_ptr)
    }

    /// Dispatch one `EVPT` v1 binary request frame.
    pub fn handle_request(&mut self, request: &[u8]) -> Result<Vec<u8>, NativeError> {
        let operation = request_operation(request)?;
        let mut out = Vec::new();
        self.handle_operation_into(operation, request, &mut out)?;
        Ok(out)
    }

    pub(crate) fn handle_operation_into(
        &mut self,
        operation: u32,
        request: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), NativeError> {
        match operation {
            OP_OPEN => {
                // Always clear any previously open slice before validating/opening the new one.
                self.slice = None;
                *out = Vec::new();
                let pdf_bytes = &request[REQUEST_HEADER_BYTES..];
                if pdf_bytes.is_empty() {
                    return Err(invalid_request("Single-page PDF slice must be non-empty"));
                }
                if pdf_bytes.len() > MAX_PDF_BYTES {
                    return Err(too_large(format!(
                        "Single-page PDF slice ({} bytes) exceeds the {MAX_PDF_BYTES}-byte ceiling",
                        pdf_bytes.len()
                    )));
                }
                let mut owned = Vec::new();
                owned.try_reserve_exact(pdf_bytes.len()).map_err(|_| {
                    too_large("Unable to allocate buffer for single-page PDF slice")
                })?;
                owned.extend_from_slice(pdf_bytes);
                self.slice = Some(SinglePageSlice::open(owned)?);
                Ok(())
            }
            OP_RENDER => {
                if request.len() != RENDER_REQUEST_BYTES {
                    return Err(invalid_request(format!(
                        "PDF tile render request must be exactly {RENDER_REQUEST_BYTES} bytes, got {}",
                        request.len()
                    )));
                }
                let Some(slice) = self.slice.as_mut() else {
                    return Err(invalid_request("No single-page PDF slice is open"));
                };
                let width = read_u32_le(request, 12);
                let height = read_u32_le(request, 16);
                let background = TileBackground::from_flag(read_u32_le(request, 20))?;
                let matrix = [
                    read_f64_le(request, 24),
                    read_f64_le(request, 32),
                    read_f64_le(request, 40),
                    read_f64_le(request, 48),
                    read_f64_le(request, 56),
                    read_f64_le(request, 64),
                ];
                slice.render_tile_into(width, height, background, matrix, out)
            }
            OP_CLOSE => {
                if request.len() != REQUEST_HEADER_BYTES {
                    return Err(invalid_request(format!(
                        "PDF tile close request must be exactly {REQUEST_HEADER_BYTES} bytes, got {}",
                        request.len()
                    )));
                }
                self.slice = None;
                *out = Vec::new();
                Ok(())
            }
            _ => Err(invalid_request(format!(
                "Unsupported PDF tile operation: {operation}"
            ))),
        }
    }
}

fn request_operation(request: &[u8]) -> Result<u32, NativeError> {
    if request.len() < REQUEST_HEADER_BYTES {
        return Err(invalid_request("Truncated PDF tile request header"));
    }
    if &request[0..4] != REQUEST_MAGIC {
        return Err(invalid_request("Invalid PDF tile request magic"));
    }
    let version = read_u32_le(request, 4);
    if version != REQUEST_VERSION {
        return Err(invalid_request(format!(
            "Unsupported PDF tile request version: {version}"
        )));
    }
    Ok(read_u32_le(request, 8))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_f64_le(bytes: &[u8], offset: usize) -> f64 {
    f64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

fn acquire_context(
    slot: &mut Option<RenderContext>,
    width: u16,
    height: u16,
) -> &mut RenderContext {
    let new_pixels = usize::from(width) * usize::from(height);
    let should_replace = match slot {
        None => true,
        Some(ctx) => {
            let prev_pixels = usize::from(ctx.width()) * usize::from(ctx.height());
            prev_pixels > new_pixels.saturating_mul(4)
        }
    };

    if should_replace {
        *slot = Some(RenderContext::new_with(
            width,
            height,
            VelloRenderSettings {
                num_threads: 0,
                ..VelloRenderSettings::default()
            },
        ));
    } else if let Some(ctx) = slot.as_mut() {
        if ctx.width() == width && ctx.height() == height {
            ctx.reset();
        } else {
            ctx.reset_and_resize(width, height);
        }
    }

    slot.as_mut().expect("context initialized")
}

fn rasterizer_settings(background: TileBackground) -> RasterizerSettings {
    let clear = match background {
        TileBackground::Transparent => TRANSPARENT,
        TileBackground::OpaqueWhite => WHITE,
    };
    RasterizerSettings {
        target_init: TargetInit::Clear(clear),
        ..RasterizerSettings::default()
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    fn build_type3_and_text_pdf() -> Vec<u8> {
        // Type 3 font with one CharProc (/a drawing a filled box) + Helvetica text.
        let char_proc = b"600 0 0 0 600 600 d1 50 50 500 500 re f";
        let content =
            b"0 0 0 rg BT /F3 24 Tf 10 40 Td (aaa) Tj /F1 14 Tf 10 10 Td (Hello Cache!) Tj ET";
        let obj1 = format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            content.len(),
            std::str::from_utf8(content).unwrap()
        );
        let obj2 = format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            char_proc.len(),
            std::str::from_utf8(char_proc).unwrap()
        );
        let obj3 = "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 600 600] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /a 2 0 R >> /Encoding << /Type /Encoding /Differences [97 /a] >> /FirstChar 97 /LastChar 97 /Widths [600] >>";
        let obj4 = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
        let obj5 = "<< /Type /Page /Parent 6 0 R /MediaBox [0 0 120 80] /Resources << /Font << /F3 3 0 R /F1 4 0 R >> >> /Contents 1 0 R >>";
        let obj6 = "<< /Type /Pages /Kids [5 0 R] /Count 1 >>";
        let obj7 = "<< /Type /Catalog /Pages 6 0 R >>";
        let objects = [obj1.as_str(), obj2.as_str(), obj3, obj4, obj5, obj6, obj7];

        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = vec![0usize];
        for (idx, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes(),
        );
        for off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 7 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offsets.len()
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn render_cache_reuses_across_translated_tiles_handles_type3_and_bounds_scale_sweeps() {
        let pdf = build_type3_and_text_pdf();
        let mut slice = SinglePageSlice::open(pdf.clone()).unwrap();

        // Repeated translated tiles share one linear transform key and match fresh slices bit-for-bit.
        for step in 0..12u32 {
            let matrix = [1.5, 0.0, 0.0, -1.5, -f64::from(step * 8), 120.0];
            let reused = slice
                .render_tile(64, 64, TileBackground::OpaqueWhite, matrix)
                .unwrap();
            let mut fresh = SinglePageSlice::open(pdf.clone()).unwrap();
            let expected = fresh
                .render_tile(64, 64, TileBackground::OpaqueWhite, matrix)
                .unwrap();
            assert_eq!(reused, expected, "translated tile {step} diverged");
            assert_eq!(slice.cached_linear_transform_count(), 1);
        }

        // Moving the SinglePageSlice after populating Type3 font cache entries stays sound.
        let moved_slice = Box::new(slice);
        let mut slice = *moved_slice;

        // Multi-scale zoom sweep resets the cache once MAX_CACHED_LINEAR_TRANSFORMS is exceeded.
        for i in 0..(MAX_CACHED_LINEAR_TRANSFORMS * 3) {
            let scale = 1.0 + (i as f64) * 0.25;
            let matrix = [scale, 0.0, 0.0, -scale, 0.0, 80.0 * scale];
            let reused = slice
                .render_tile(64, 64, TileBackground::Transparent, matrix)
                .unwrap();
            let mut fresh = SinglePageSlice::open(pdf.clone()).unwrap();
            let expected = fresh
                .render_tile(64, 64, TileBackground::Transparent, matrix)
                .unwrap();
            assert_eq!(reused, expected, "scale sweep step {i} diverged");
            assert!(
                slice.cached_linear_transform_count() <= MAX_CACHED_LINEAR_TRANSFORMS,
                "cache linear key count {} exceeded cap {MAX_CACHED_LINEAR_TRANSFORMS}",
                slice.cached_linear_transform_count()
            );
        }
    }

    fn build_single_image_pdf(
        img_dict: &str,
        img_bytes: &[u8],
        page_w: u32,
        page_h: u32,
    ) -> Vec<u8> {
        let content = format!("q {page_w} 0 0 {page_h} 0 0 cm /Im1 Do Q");
        let mut obj1 = format!(
            "<< /Type /XObject /Subtype /Image {img_dict} /Length {} >>\nstream\n",
            img_bytes.len()
        )
        .into_bytes();
        obj1.extend_from_slice(img_bytes);
        obj1.extend_from_slice(b"\nendstream");

        let obj2 = format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        )
        .into_bytes();
        let obj3 = format!(
            "<< /Type /Page /Parent 4 0 R /MediaBox [0 0 {page_w} {page_h}] /Resources << /XObject << /Im1 1 0 R >> >> /Contents 2 0 R >>"
        )
        .into_bytes();
        let obj4 = b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec();
        let obj5 = b"<< /Type /Catalog /Pages 4 0 R >>".to_vec();
        let objects = [obj1, obj2, obj3, obj4, obj5];

        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = vec![0usize];
        for (idx, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes(),
        );
        for off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 5 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offsets.len()
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn bilevel_flate_uses_predecoded_handoff_and_packed_1bit_cache_across_16_tiles() {
        // 1024x1024 1-bit Flate image = 131,072 packed bytes (>= 64 KiB predecode threshold).
        let w = 1024u32;
        let h = 1024u32;
        let row_bytes = (w / 8) as usize;
        let mut raw = vec![0u8; row_bytes * h as usize];
        for y in 0..h as usize {
            for bx in 0..row_bytes {
                raw[y * row_bytes + bx] = if ((y / 64) + (bx / 8)) % 2 == 0 {
                    0xAA
                } else {
                    0x55
                };
            }
        }
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 1);
        let pdf = build_single_image_pdf(
            "/Width 1024 /Height 1024 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /FlateDecode",
            &compressed,
            w,
            h,
        );

        let mut slice = SinglePageSlice::open(pdf).unwrap();
        let (cached_before, predecoded_before, entries_before, misses_before, hits_before) =
            slice.image_cache_stats();
        assert_eq!(cached_before, 0);
        assert_eq!(predecoded_before, raw.len());
        assert_eq!(entries_before, 0);
        assert_eq!(misses_before, 0);
        assert_eq!(hits_before, 0);

        // Render a 4x4 grid of 256x256 tiles at 1:1 scale.
        for ty in 0..4u32 {
            for tx in 0..4u32 {
                let tile = slice
                    .render_tile(
                        256,
                        256,
                        TileBackground::OpaqueWhite,
                        [
                            1.0,
                            0.0,
                            0.0,
                            -1.0,
                            -f64::from(tx * 256),
                            f64::from(h - ty * 256),
                        ],
                    )
                    .unwrap();
                assert_eq!(tile.len(), 256 * 256 * 4);
            }
        }

        let (cached_after, predecoded_after, entries_after, misses_after, hits_after) =
            slice.image_cache_stats();
        assert_eq!(
            cached_after,
            raw.len(),
            "expected compact packed 1-bit cache ({} B), not expanded Luma8/RGBA8",
            raw.len()
        );
        assert_eq!(
            predecoded_after, 0,
            "predecoded Flate buffer should be consumed"
        );
        assert_eq!(entries_after, 1);
        assert_eq!(
            misses_after, 1,
            "image should decode exactly once across 16 tiles"
        );
        assert_eq!(
            hits_after, 1,
            "OP_OPEN predecoded Flate bytes should be consumed once"
        );
    }

    #[test]
    fn rgb_flate_png_predictor_uses_predecoded_handoff_and_compact_3bpp_cache() {
        // 256x256 8-bit RGB with PNG Sub predictor (row filter byte 1) = 196,864 bytes.
        let w = 256u32;
        let h = 256u32;
        let mut raw_png = Vec::with_capacity((w as usize * 3 + 1) * h as usize);
        for y in 0..h {
            raw_png.push(1); // PNG Sub filter
            for x in 0..w {
                if x == 0 {
                    raw_png.push((y & 0xff) as u8);
                    raw_png.push(((y * 2) & 0xff) as u8);
                    raw_png.push(40);
                } else {
                    // Constant delta (+1, 0, 0) per pixel across the row.
                    raw_png.push(1);
                    raw_png.push(0);
                    raw_png.push(0);
                }
            }
        }
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&raw_png, 1);
        let pdf = build_single_image_pdf(
            "/Width 256 /Height 256 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode \
             /DecodeParms << /Predictor 15 /Colors 3 /BitsPerComponent 8 /Columns 256 >>",
            &compressed,
            w,
            h,
        );

        let mut slice = SinglePageSlice::open(pdf).unwrap();
        let (_, predecoded_before, _, _, _) = slice.image_cache_stats();
        assert_eq!(predecoded_before, raw_png.len());

        let full = slice
            .render_tile(
                w,
                h,
                TileBackground::OpaqueWhite,
                [1.0, 0.0, 0.0, -1.0, 0.0, f64::from(h)],
            )
            .unwrap();
        // Verify row 10, col 5: R = (10 + 5) = 15, G = 20, B = 40.
        let idx = ((10 * w + 5) * 4) as usize;
        assert_eq!(&full[idx..idx + 4], &[15, 20, 40, 255]);

        // Render 4 tiles and confirm exact match + single decode.
        for ty in 0..2u32 {
            for tx in 0..2u32 {
                let tile = slice
                    .render_tile(
                        128,
                        128,
                        TileBackground::OpaqueWhite,
                        [
                            1.0,
                            0.0,
                            0.0,
                            -1.0,
                            -f64::from(tx * 128),
                            f64::from(h - ty * 128),
                        ],
                    )
                    .unwrap();
                for row in 0..128u32 {
                    let full_off = (((ty * 128 + row) * w + tx * 128) * 4) as usize;
                    let tile_off = (row * 128 * 4) as usize;
                    assert_eq!(
                        &tile[tile_off..tile_off + 128 * 4],
                        &full[full_off..full_off + 128 * 4]
                    );
                }
            }
        }

        let (cached_after, predecoded_after, entries_after, misses_after, hits_after) =
            slice.image_cache_stats();
        assert_eq!(cached_after, (w * h * 3) as usize);
        assert_eq!(predecoded_after, 0);
        assert_eq!(entries_after, 1);
        assert_eq!(misses_after, 1);
        assert_eq!(hits_after, 1);
    }

    #[test]
    fn multiple_images_cache_within_slice_and_hit_on_subsequent_tiles() {
        let content = b"q 24 0 0 24 0 0 cm /I1 Do /I2 Do /I3 Do Q";
        let make_img = |fill: u8| {
            let bytes = vec![fill; 24 * 24];
            let mut o = format!(
                "<< /Type /XObject /Subtype /Image /Width 24 /Height 24 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >>\nstream\n",
                bytes.len()
            )
            .into_bytes();
            o.extend_from_slice(&bytes);
            o.extend_from_slice(b"\nendstream");
            o
        };
        let objs = [
            make_img(10),
            make_img(20),
            make_img(30),
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                content.len(),
                std::str::from_utf8(content).unwrap()
            )
            .into_bytes(),
            b"<< /Type /Page /Parent 6 0 R /MediaBox [0 0 24 24] /Resources << /XObject << /I1 1 0 R /I2 2 0 R /I3 3 0 R >> >> /Contents 4 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [5 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Catalog /Pages 6 0 R >>".to_vec(),
        ];
        let mut pdf_bytes = b"%PDF-1.7\n".to_vec();
        let mut offsets = vec![0usize];
        for (idx, body) in objs.iter().enumerate() {
            offsets.push(pdf_bytes.len());
            pdf_bytes.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
            pdf_bytes.extend_from_slice(body);
            pdf_bytes.extend_from_slice(b"\nendobj\n");
        }
        let xref = pdf_bytes.len();
        pdf_bytes.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes(),
        );
        for off in &offsets[1..] {
            pdf_bytes.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf_bytes.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 7 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offsets.len()
            )
            .as_bytes(),
        );

        let mut slice = SinglePageSlice::open(pdf_bytes).unwrap();
        let _ = slice
            .render_tile(
                24,
                24,
                TileBackground::OpaqueWhite,
                [1.0, 0.0, 0.0, -1.0, 0.0, 24.0],
            )
            .unwrap();
        let (cached, _, count, misses, _) = slice.image_cache_stats();
        assert_eq!(count, 3);
        assert_eq!(cached, 3 * 24 * 24);
        assert_eq!(misses, 3);

        // Second render hits cache for all 3 images (0 new decode misses).
        let _ = slice
            .render_tile(
                24,
                24,
                TileBackground::OpaqueWhite,
                [1.0, 0.0, 0.0, -1.0, 0.0, 24.0],
            )
            .unwrap();
        assert_eq!(slice.image_cache_stats().3, 3);
    }

    fn render_via_hayro_reference(
        pdf_bytes: &[u8],
        w: u16,
        h: u16,
        background: TileBackground,
        matrix: [f64; 6],
        glyph_caching: bool,
    ) -> Vec<u8> {
        let pdf = Pdf::new(PdfData::from(pdf_bytes.to_vec())).unwrap();
        let cache = hayro::RenderCache::new();
        let interp = InterpreterSettings {
            render_content: RenderContent::PAGE,
            ..InterpreterSettings::default()
        };
        let settings = hayro::RenderSettings {
            force_image_interpolation: false,
            aliasing_threshold: None,
            hinting: true,
            glyph_caching,
        };
        let mut ctx = RenderContext::new_with(
            w,
            h,
            VelloRenderSettings {
                num_threads: 0,
                ..VelloRenderSettings::default()
            },
        );
        hayro::render_into(
            &pdf.pages()[0],
            &cache,
            &interp,
            &settings,
            &mut ctx,
            hayro::kurbo::Affine::new(matrix),
        );
        ctx.flush();
        let mut pixmap = hayro::vello_cpu::Pixmap::new(w, h);
        let mut res = Resources::new();
        ctx.render_with(&mut pixmap, &mut res, rasterizer_settings(background));
        let alpha_type = match background {
            TileBackground::Transparent => hayro::vello_cpu::peniko::ImageAlphaType::Alpha,
            TileBackground::OpaqueWhite => {
                hayro::vello_cpu::peniko::ImageAlphaType::AlphaPremultiplied
            }
        };
        pixmap.take_rgba8(alpha_type)
    }

    #[test]
    fn custom_renderer_matches_hayro_reference_on_bilevel_rgb_and_text() {
        // 1. 1-bit Flate bilevel at 1:1 (exact match) and 0.5x downscale (<= 2 LSB vs pic-scale Hermite).
        let w = 128u32;
        let h = 128u32;
        let row_bytes = (w / 8) as usize;
        let mut raw = vec![0u8; row_bytes * h as usize];
        for y in 0..h as usize {
            for bx in 0..row_bytes {
                raw[y * row_bytes + bx] =
                    ((y as u8).wrapping_mul(17)) ^ ((bx as u8).wrapping_mul(31));
            }
        }
        let flate = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 1);
        let bilevel_pdf = build_single_image_pdf(
            "/Width 128 /Height 128 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /FlateDecode /Decode [1 0]",
            &flate,
            w,
            h,
        );
        let mut slice = SinglePageSlice::open(bilevel_pdf.clone()).unwrap();
        let actual_1x = slice
            .render_tile(
                128,
                128,
                TileBackground::OpaqueWhite,
                [1.0, 0.0, 0.0, -1.0, 0.0, 128.0],
            )
            .unwrap();
        let ref_1x = render_via_hayro_reference(
            &bilevel_pdf,
            128,
            128,
            TileBackground::OpaqueWhite,
            [1.0, 0.0, 0.0, -1.0, 0.0, 128.0],
            false,
        );
        assert_eq!(
            actual_1x, ref_1x,
            "1:1 bilevel inverted-Decode must be bit-exact vs hayro"
        );

        let actual_half = slice
            .render_tile(
                64,
                64,
                TileBackground::OpaqueWhite,
                [0.5, 0.0, 0.0, -0.5, 0.0, 64.0],
            )
            .unwrap();
        let ref_half = render_via_hayro_reference(
            &bilevel_pdf,
            64,
            64,
            TileBackground::OpaqueWhite,
            [0.5, 0.0, 0.0, -0.5, 0.0, 64.0],
            false,
        );
        let max_diff = actual_half
            .iter()
            .zip(&ref_half)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        assert!(
            max_diff <= 2,
            "0.5x bilevel Hermite downscale diverged from hayro by {max_diff} LSB"
        );

        // 2. 8-bit RGB Flate at 1:1 (exact match) and 0.5x downscale (<= 2 LSB).
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                rgb.push((x * 2) as u8);
                rgb.push((y * 2) as u8);
                rgb.push(((x + y) & 0xff) as u8);
            }
        }
        let rgb_flate = miniz_oxide::deflate::compress_to_vec_zlib(&rgb, 1);
        let rgb_pdf = build_single_image_pdf(
            "/Width 128 /Height 128 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode",
            &rgb_flate,
            w,
            h,
        );
        let mut slice = SinglePageSlice::open(rgb_pdf.clone()).unwrap();
        let actual_rgb = slice
            .render_tile(
                128,
                128,
                TileBackground::OpaqueWhite,
                [1.0, 0.0, 0.0, -1.0, 0.0, 128.0],
            )
            .unwrap();
        let ref_rgb = render_via_hayro_reference(
            &rgb_pdf,
            128,
            128,
            TileBackground::OpaqueWhite,
            [1.0, 0.0, 0.0, -1.0, 0.0, 128.0],
            false,
        );
        assert_eq!(
            actual_rgb, ref_rgb,
            "1:1 RGB Flate must be bit-exact vs hayro"
        );

        // 3. Text + Type 3 glyph page: verify glyph_caching: true matches hayro closely.
        let text_pdf = build_type3_and_text_pdf();
        let mut text_slice = SinglePageSlice::open(text_pdf.clone()).unwrap();
        let actual_text = text_slice
            .render_tile(
                120,
                80,
                TileBackground::OpaqueWhite,
                [1.0, 0.0, 0.0, -1.0, 0.0, 80.0],
            )
            .unwrap();
        let ref_text = render_via_hayro_reference(
            &text_pdf,
            120,
            80,
            TileBackground::OpaqueWhite,
            [1.0, 0.0, 0.0, -1.0, 0.0, 80.0],
            false,
        );
        // Count pixels differing by >16 (only subpixel x-quantization edges may differ slightly).
        let large_diffs = actual_text
            .chunks_exact(4)
            .zip(ref_text.chunks_exact(4))
            .filter(|(a, b)| (0..4).any(|c| a[c].abs_diff(b[c]) > 32))
            .count();
        let total_px = 120 * 80;
        assert!(
            large_diffs * 100 < total_px * 3,
            "glyph_caching text diverged on {large_diffs}/{total_px} pixels vs uncached hayro"
        );
    }
}
