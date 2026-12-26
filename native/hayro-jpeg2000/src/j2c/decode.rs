use alloc::boxed::Box;
use alloc::vec::Vec;

use super::bitplane::{BitPlaneDecodeBuffers, BitPlaneDecodeContext, BitPlaneDecodeResult};
use super::build::{CodeBlock, Decomposition, Layer, Precinct, Segment, SubBand, SubBandType};
use super::codestream::{ComponentInfo, Header, QuantizationStyle, WaveletTransform};
use super::idwt::IDWTOutput;
use super::progression::{ProgressionData, progression_iterator};
use super::tag_tree::TagNode;
use super::tile::{ComponentTile, ResolutionTile, Tile};
use super::{ComponentData, bitplane, build, idwt, mct, segment, tile};
use crate::cancel::Cancel;
use crate::error::{DecodingError, Result, TileError, ValidationError, bail};
use crate::j2c::segment::MAX_BITPLANE_COUNT;
use crate::math::{self, Level, SimdBuffer, dispatch, f32x8};
use crate::reader::BitReader;
use core::ops::Range;

pub(crate) fn decode<'a>(
    data: &'a [u8],
    header: &'a Header,
    ctx: &mut DecoderContext<'a>,
    cancel: Cancel<'_>,
) -> Result<()> {
    decode_raw(data, header, ctx, cancel, true, None, false)?;
    Ok(())
}

pub(crate) fn decode_raw<'a>(
    data: &'a [u8],
    header: &'a Header,
    ctx: &mut DecoderContext<'a>,
    cancel: Cancel<'_>,
    do_sign_shift: bool,
    decode_component_mask: Option<&[bool]>,
    defer_mct: bool,
) -> Result<Option<WaveletTransform>> {
    let mut reader = BitReader::new(data);
    let tiles = tile::parse(&mut reader, header)?;

    if tiles.is_empty() {
        bail!(TileError::Invalid);
    }

    validate_stream_precincts(data.len(), &tiles, header, decode_component_mask)?;

    let single_tile = tiles.len() == 1;
    ctx.reset(
        header,
        &tiles[0],
        cancel,
        decode_component_mask,
        single_tile,
    )?;
    for tile in &tiles {
        cancel.check()?;

        let progression_iterator = progression_iterator(tile, header)?;

        decode_tile(
            tile,
            header,
            progression_iterator,
            &mut ctx.tile_decode_context,
            &mut ctx.channel_data,
            &mut ctx.storage,
            cancel,
            decode_component_mask,
            single_tile,
        )?;
    }

    // Assumes either all tiles or none use MCT.
    if tiles[0].mct {
        if defer_mct {
            let transform = mct::validate(&ctx.channel_data, &tiles[0].component_infos, header)?;
            if do_sign_shift {
                apply_sign_shift(&mut ctx.channel_data, &header.component_infos, cancel)?;
            }
            return Ok(transform);
        }

        let fused_offsets = (do_sign_shift && ctx.channel_data.len() >= 3).then(|| {
            [
                (1_u32 << (header.component_infos[0].size_info.precision - 1)) as f32,
                (1_u32 << (header.component_infos[1].size_info.precision - 1)) as f32,
                (1_u32 << (header.component_infos[2].size_info.precision - 1)) as f32,
            ]
        });

        let applied = mct::apply_inverse(
            &mut ctx.channel_data,
            &tiles[0].component_infos,
            header,
            fused_offsets,
            cancel,
        )?;

        if do_sign_shift {
            if applied && fused_offsets.is_some() {
                apply_sign_shift(
                    &mut ctx.channel_data[3..],
                    &header.component_infos[3..],
                    cancel,
                )?;
            } else {
                apply_sign_shift(&mut ctx.channel_data, &header.component_infos, cancel)?;
            }
        }
    } else if do_sign_shift {
        apply_sign_shift(&mut ctx.channel_data, &header.component_infos, cancel)?;
    }

    Ok(None)
}

/// Verifies that the codestream contains enough packet bytes for the decoded
/// resolution levels before full-frame sample buffers are reserved.
///
/// ISO/IEC 15444-1 Annex B.10.1 byte-aligns every packet header, so even a
/// completely blank (all-zero) precinct still consumes at least 1 byte (`0x00`)
/// in layer 0. No valid (untruncated) codestream can have fewer tile-part + PPM
/// bytes than its decoded layer-0 precinct count, so this stops headers that
/// promise vastly more than the stream can hold even under Linux overcommit
/// without rejecting any healthy image (including blank areas that compress to
/// almost nothing).
fn validate_stream_precincts(
    codestream_len: usize,
    tiles: &[Tile<'_>],
    header: &Header,
    decode_component_mask: Option<&[bool]>,
) -> Result<()> {
    let mut raw_available: usize = header.ppm_packets.iter().map(Vec::len).sum();
    for tile in tiles {
        for tp in &tile.tile_parts {
            raw_available = raw_available.saturating_add(tp.packet_bytes());
        }
    }
    let available_bytes = raw_available.min(codestream_len) as u64;

    let mut required_precincts = 0_u64;
    for tile in tiles {
        for (idx, component_tile) in tile.component_tiles().enumerate() {
            if let Some(mask) = decode_component_mask
                && !mask[idx]
            {
                continue;
            }
            let decoded_resolutions = component_tile
                .component_info
                .num_resolution_levels()
                .checked_sub(header.skipped_resolution_levels)
                .filter(|r| *r > 0)
                .ok_or(ValidationError::InvalidComponentMetadata)?;
            for resolution in 0..decoded_resolutions {
                let res_tile = ResolutionTile::new(component_tile, resolution);
                required_precincts = required_precincts
                    .checked_add(res_tile.num_precincts())
                    .ok_or(ValidationError::ImageTooLarge)?;
                if required_precincts > available_bytes {
                    bail!(ValidationError::ImageTooLarge);
                }
            }
        }
    }

    Ok(())
}

/// A decoder context for decoding JPEG2000 images.
#[derive(Default)]
pub struct DecoderContext<'a> {
    tile_decode_context: TileDecodeContext,
    pub(crate) channel_data: Vec<ComponentData>,
    storage: DecompositionStorage<'a>,
}

impl DecoderContext<'_> {
    fn reset(
        &mut self,
        header: &Header,
        initial_tile: &Tile<'_>,
        cancel: Cancel<'_>,
        decode_component_mask: Option<&[bool]>,
        single_tile: bool,
    ) -> Result<()> {
        self.tile_decode_context.reset();
        self.storage.reset();

        let num_comps = initial_tile.component_infos.len();
        self.channel_data.truncate(num_comps);
        if num_comps > self.channel_data.len() {
            self.channel_data
                .try_reserve(num_comps - self.channel_data.len())
                .map_err(|_| ValidationError::ImageTooLarge)?;
        }
        let image_w = header.size_data.image_width();
        let image_h = header.size_data.image_height();
        let sample_count = (image_w as usize)
            .checked_mul(image_h as usize)
            .ok_or(ValidationError::ImageTooLarge)?;
        let (img_x0, img_y0) = (
            header.size_data.image_x_offset(),
            header.size_data.image_y_offset(),
        );
        for (idx, info) in initial_tile.component_infos.iter().enumerate() {
            cancel.check()?;
            let needed = decode_component_mask.is_none_or(|m| m[idx]);
            // For full-frame single-tile unit-scaled components, `store()` swaps in
            // `idwt_output.coefficients` directly, avoiding an extra zero-filled buffer.
            let will_swap = needed
                && sample_count > 0
                && single_tile
                && info.size_info.horizontal_resolution == 1
                && info.size_info.vertical_resolution == 1
                && initial_tile.rect.x0 == img_x0
                && initial_tile.rect.y0 == img_y0
                && initial_tile.rect.width() == image_w
                && initial_tile.rect.height() == image_h
                && header.skipped_resolution_levels == 0;
            let target_len = if needed && !will_swap {
                sample_count
            } else {
                0
            };
            if let Some(existing) = self.channel_data.get_mut(idx) {
                existing.bit_depth = info.size_info.precision;
                if !will_swap {
                    existing.container.try_reset_zeros(target_len)?;
                }
            } else {
                self.channel_data.push(ComponentData {
                    container: SimdBuffer::try_zeros(target_len)?,
                    bit_depth: info.size_info.precision,
                });
            }
        }

        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_tile<'a, 'b>(
    tile: &'b Tile<'a>,
    header: &Header,
    progression_iterator: Box<dyn Iterator<Item = ProgressionData> + '_>,
    tile_ctx: &mut TileDecodeContext,
    channel_data: &mut [ComponentData],
    storage: &mut DecompositionStorage<'a>,
    cancel: Cancel<'_>,
    decode_component_mask: Option<&[bool]>,
    single_tile: bool,
) -> Result<()> {
    storage.reset();

    build::build(tile, storage, header.skipped_resolution_levels, cancel)?;
    segment::parse(tile, progression_iterator, header, storage, cancel)?;

    for (idx, component_info) in header.component_infos.iter().enumerate() {
        if let Some(mask) = decode_component_mask
            && !mask[idx]
        {
            continue;
        }
        cancel.check()?;

        decode_component_tile_bit_planes(idx, tile, tile_ctx, storage, header, cancel)?;
        idwt::apply(
            storage,
            tile_ctx,
            idx,
            header,
            component_info.wavelet_transform(),
            cancel,
        )?;
        // MCT is deferred until all tiles are stored so IDWT buffers can be reused per component.
        store(
            tile,
            header,
            tile_ctx,
            &mut channel_data[idx],
            component_info,
            single_tile,
            cancel,
        )?;
    }

    Ok(())
}

#[derive(Clone)]
pub(crate) struct TileDecompositions {
    pub(crate) first_ll_sub_band: usize,
    pub(crate) decompositions: Range<usize>,
}

impl TileDecompositions {
    pub(crate) fn sub_band_iter(
        &self,
        resolution: u8,
        decompositions: &[Decomposition],
    ) -> SubBandIter {
        let indices = if resolution == 0 {
            [
                self.first_ll_sub_band,
                self.first_ll_sub_band,
                self.first_ll_sub_band,
            ]
        } else {
            decompositions[self.decompositions.clone()][resolution as usize - 1].sub_bands
        };

        SubBandIter {
            next_idx: 0,
            indices,
            resolution,
        }
    }
}

#[derive(Clone)]
pub(crate) struct SubBandIter {
    resolution: u8,
    next_idx: usize,
    indices: [usize; 3],
}

impl Iterator for SubBandIter {
    type Item = usize;

    fn next(&mut self) -> Option<Self::Item> {
        let value = if self.resolution == 0 {
            if self.next_idx > 0 {
                None
            } else {
                Some(self.indices[0])
            }
        } else if self.next_idx >= self.indices.len() {
            None
        } else {
            Some(self.indices[self.next_idx])
        };

        self.next_idx += 1;

        value
    }
}

#[derive(Default)]
pub(crate) struct DecompositionStorage<'a> {
    pub(crate) segments: Vec<Segment<'a>>,
    pub(crate) layers: Vec<Layer>,
    pub(crate) code_blocks: Vec<CodeBlock>,
    pub(crate) precincts: Vec<Precinct>,
    pub(crate) tag_tree_nodes: Vec<TagNode>,
    pub(crate) coefficients: Vec<f32>,
    pub(crate) coefficients_dirty: bool,
    pub(crate) sub_bands: Vec<SubBand>,
    pub(crate) decompositions: Vec<Decomposition>,
    pub(crate) tile_decompositions: Vec<TileDecompositions>,
}

impl DecompositionStorage<'_> {
    fn reset(&mut self) {
        self.segments.clear();
        self.layers.clear();
        self.code_blocks.clear();
        self.precincts.clear();
        self.sub_bands.clear();
        self.decompositions.clear();
        self.tile_decompositions.clear();
        self.tag_tree_nodes.clear();
    }
}

#[derive(Default)]
pub(crate) struct TileDecodeContext {
    pub(crate) idwt_output: IDWTOutput,
    pub(crate) idwt_scratch_buffer: Vec<f32>,
    pub(crate) idwt_low_buffer: Vec<f32>,
    pub(crate) idwt_high_buffer: Vec<f32>,
    pub(crate) idwt_vstrip_buffer: Vec<f32>,
    pub(crate) bit_plane_decode_context: BitPlaneDecodeContext,
    pub(crate) bit_plane_decode_buffers: BitPlaneDecodeBuffers,
}

impl TileDecodeContext {
    fn reset(&mut self) {}
}

fn decode_component_tile_bit_planes<'a>(
    component_idx: usize,
    tile: &Tile<'a>,
    tile_ctx: &mut TileDecodeContext,
    storage: &mut DecompositionStorage<'a>,
    header: &Header,
    cancel: Cancel<'_>,
) -> Result<()> {
    let component_info = &tile.component_infos[component_idx];

    for resolution in 0..component_info.num_resolution_levels() - header.skipped_resolution_levels {
        let tile_composition = &storage.tile_decompositions[component_idx];
        let sub_band_iter = tile_composition.sub_band_iter(resolution, &storage.decompositions);

        for sub_band_idx in sub_band_iter {
            decode_sub_band_bitplanes(
                sub_band_idx,
                resolution,
                component_info,
                tile_ctx,
                storage,
                header,
                cancel,
            )?;
        }
    }

    Ok(())
}

fn decode_sub_band_bitplanes(
    sub_band_idx: usize,
    resolution: u8,
    component_info: &ComponentInfo,
    tile_ctx: &mut TileDecodeContext,
    storage: &mut DecompositionStorage<'_>,
    header: &Header,
    cancel: Cancel<'_>,
) -> Result<()> {
    let sub_band = &storage.sub_bands[sub_band_idx];

    let quantised =
        component_info.quantization_info.quantization_style != QuantizationStyle::NoQuantization;
    let irreversible = component_info.wavelet_transform() == WaveletTransform::Irreversible97;
    let dequantization_step = {
        if !quantised {
            1.0
        } else {
            let (exponent, mantissa) =
                component_info.exponent_mantissa(sub_band.sub_band_type, resolution)?;

            let r_b = {
                let log_gain = if irreversible {
                    // Paired with TWO_INV_KAPPA in idwt::filter_97i (matches OpenJPEG 2.5.4).
                    0
                } else {
                    match sub_band.sub_band_type {
                        SubBandType::LowLow => 0,
                        SubBandType::LowHigh => 1,
                        SubBandType::HighLow => 1,
                        SubBandType::HighHigh => 2,
                    }
                };

                component_info.size_info.precision as u16 + log_gain
            };

            let exp_diff = r_b as i32 - exponent as i32;
            let pow2 = if exp_diff >= 0 {
                (1_u64 << exp_diff) as f64
            } else {
                1.0 / (1_u64 << (-exp_diff)) as f64
            };
            ((1.0 + (mantissa as f64) / 2048.0) * pow2) as f32
        }
    };

    let num_bitplanes = {
        let (exponent, _) = component_info.exponent_mantissa(sub_band.sub_band_type, resolution)?;
        let num_bitplanes = (component_info.quantization_info.guard_bits as u16)
            .checked_add(exponent)
            .and_then(|x| x.checked_sub(1))
            .and_then(|x| x.checked_add(component_info.roi_shift as u16))
            .ok_or(DecodingError::InvalidBitplaneCount)?;

        if num_bitplanes > MAX_BITPLANE_COUNT as u16 {
            bail!(DecodingError::TooManyBitplanes);
        }

        num_bitplanes as u8
    };

    let sb_rect = sub_band.rect;
    let sb_width = sb_rect.width() as usize;
    let sb_height = sb_rect.height() as usize;
    let sb_area = sb_width * sb_height;
    let sub_band_type = sub_band.sub_band_type;
    let sub_band_coeffs = sub_band.coefficients.clone();
    let precincts_range = sub_band.precincts.clone();
    let half_step = 0.5_f32 * dequantization_step;

    let mut sub_band_prezeroed = !storage.coefficients_dirty;
    if !sub_band_prezeroed && sb_area > 0 {
        let mut covered_area = 0_usize;
        for precinct_idx in precincts_range.clone() {
            for cb_idx in storage.precincts[precinct_idx].code_blocks.clone() {
                let rect = storage.code_blocks[cb_idx].rect;
                covered_area += rect.width() as usize * rect.height() as usize;
            }
        }
        if covered_area < sb_area {
            storage.coefficients[sub_band_coeffs.clone()].fill(0.0);
            sub_band_prezeroed = true;
        }
    }

    for precinct_idx in precincts_range {
        let code_blocks_range = storage.precincts[precinct_idx].code_blocks.clone();
        for cb_idx in code_blocks_range {
            let code_block = &storage.code_blocks[cb_idx];
            let cb_rect = code_block.rect;
            let x_offset = (cb_rect.x0 - sb_rect.x0) as usize;
            let y_offset = (cb_rect.y0 - sb_rect.y0) as usize;
            let cb_w = cb_rect.width() as usize;
            let cb_h = cb_rect.height() as usize;

            if code_block.number_of_coding_passes == 0 {
                if !sub_band_prezeroed {
                    zero_code_block_rect(
                        &mut storage.coefficients[sub_band_coeffs.clone()],
                        sb_width,
                        x_offset,
                        y_offset,
                        cb_w,
                        cb_h,
                    );
                }
                continue;
            }
            cancel.check()?;

            let decode_result = bitplane::decode(
                code_block,
                sub_band_type,
                num_bitplanes,
                &component_info.coding_style.parameters.code_block_style,
                irreversible,
                component_info.roi_shift,
                tile_ctx,
                storage,
                header.strict,
            )?;

            let base_store = &mut storage.coefficients[sub_band_coeffs.clone()];

            match decode_result {
                BitPlaneDecodeResult::Skipped => {
                    if !sub_band_prezeroed {
                        zero_code_block_rect(base_store, sb_width, x_offset, y_offset, cb_w, cb_h);
                    }
                }
                BitPlaneDecodeResult::Fast => {
                    storage.coefficients_dirty = true;
                    let cb_w = tile_ctx.bit_plane_decode_context.width as usize;
                    let cb_h = tile_ctx.bit_plane_decode_context.height as usize;
                    let stripe_coeffs = &tile_ctx.bit_plane_decode_context.stripe_coeffs;

                    if irreversible {
                        dequantize_fast_code_block::<false, true>(
                            stripe_coeffs,
                            base_store,
                            sb_width,
                            x_offset,
                            y_offset,
                            cb_w,
                            cb_h,
                            half_step,
                        );
                    } else if !quantised {
                        dequantize_fast_code_block::<true, false>(
                            stripe_coeffs,
                            base_store,
                            sb_width,
                            x_offset,
                            y_offset,
                            cb_w,
                            cb_h,
                            1.0,
                        );
                    } else {
                        dequantize_fast_code_block::<true, true>(
                            stripe_coeffs,
                            base_store,
                            sb_width,
                            x_offset,
                            y_offset,
                            cb_w,
                            cb_h,
                            dequantization_step,
                        );
                    }
                }
                BitPlaneDecodeResult::Slow => {
                    storage.coefficients_dirty = true;
                    let mut base_idx = y_offset * sb_width + x_offset;

                    for (coefficients, coefficient_states) in
                        tile_ctx.bit_plane_decode_context.coefficient_rows()
                    {
                        let out_row = &mut base_store[base_idx..];

                        for ((output, coefficient), coefficient_state) in
                            out_row.iter_mut().zip(coefficients).zip(coefficient_states)
                        {
                            *output = coefficient.reconstructed(
                                coefficient_state,
                                irreversible,
                                component_info.roi_shift,
                            );
                            *output *= dequantization_step;
                        }

                        base_idx += sb_width;
                    }
                }
            }
        }
    }

    Ok(())
}

#[inline]
fn zero_code_block_rect(
    base_store: &mut [f32],
    sb_width: usize,
    x_offset: usize,
    y_offset: usize,
    cb_w: usize,
    cb_h: usize,
) {
    if cb_w == 0 || cb_h == 0 {
        return;
    }
    if cb_w == sb_width && x_offset == 0 {
        let start = y_offset * sb_width;
        base_store[start..start + cb_h * sb_width].fill(0.0);
    } else {
        for dy in 0..cb_h {
            let row_start = (y_offset + dy) * sb_width + x_offset;
            base_store[row_start..row_start + cb_w].fill(0.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn dequantize_fast_code_block<const SHIFT_RIGHT_1: bool, const SCALE: bool>(
    stripe_coeffs: &[u32],
    base_store: &mut [f32],
    sb_width: usize,
    x_offset: usize,
    y_offset: usize,
    cb_w: usize,
    cb_h: usize,
    step: f32,
) {
    let full_stripes = cb_h / 4;
    let rem = cb_h % 4;

    if full_stripes > 0 {
        dispatch!(Level::new(), simd => {
            for sy in 0..full_stripes {
                let y = y_offset + sy * 4;
                let row0_idx = y * sb_width + x_offset;
                let (r0, rest) = base_store[row0_idx..].split_at_mut(sb_width);
                let (r1, rest) = rest.split_at_mut(sb_width);
                let (r2, r3) = rest.split_at_mut(sb_width);
                let stripe_slice = &stripe_coeffs[sy * cb_w * 4..(sy + 1) * cb_w * 4];
                math::dequantize_stripe_rows::<_, SHIFT_RIGHT_1, SCALE>(
                    simd,
                    stripe_slice,
                    &mut r0[..cb_w],
                    &mut r1[..cb_w],
                    &mut r2[..cb_w],
                    &mut r3[..cb_w],
                    step,
                );
            }
        });
    }

    if rem > 0 {
        let y = y_offset + full_stripes * 4;
        let stripe_base = full_stripes * cb_w * 4;
        for lane in 0..rem {
            let row_idx = (y + lane) * sb_width + x_offset;
            let row = &mut base_store[row_idx..row_idx + cb_w];
            for (x, dst) in row.iter_mut().enumerate() {
                let c = stripe_coeffs[stripe_base + x * 4 + lane];
                *dst = math::dequantize_coeff_scalar::<SHIFT_RIGHT_1, SCALE>(c, step);
            }
        }
    }
}

fn apply_sign_shift(
    channel_data: &mut [ComponentData],
    component_infos: &[ComponentInfo],
    cancel: Cancel<'_>,
) -> Result<()> {
    if channel_data.is_empty() {
        return Ok(());
    }

    dispatch!(Level::new(), simd => {
        for (channel, component_info) in channel_data.iter_mut().zip(component_infos.iter()) {
            cancel.check()?;

            let offset = (1_u32 << (component_info.size_info.precision - 1)) as f32;
            let offset_v = f32x8::splat(simd, offset);
            for chunk in channel.container.as_chunks_mut::<8>().0 {
                let v = f32x8::from_slice(simd, chunk);
                (v + offset_v).store(chunk);
            }
        }
        Ok(())
    })
}

fn store<'a>(
    tile: &'a Tile<'a>,
    header: &Header,
    tile_ctx: &mut TileDecodeContext,
    channel_data: &mut ComponentData,
    component_info: &ComponentInfo,
    single_tile: bool,
    cancel: Cancel<'_>,
) -> Result<()> {
    let idwt_output = &mut tile_ctx.idwt_output;

    let component_tile = ComponentTile::new(tile, component_info);
    let resolution_tile = ResolutionTile::new(
        component_tile,
        component_info.num_resolution_levels() - 1 - header.skipped_resolution_levels,
    );

    if idwt_output.rect.width() == 0 || idwt_output.rect.height() == 0 {
        return Ok(());
    }

    let (scale_x, scale_y) = (
        component_info.size_info.horizontal_resolution,
        component_info.size_info.vertical_resolution,
    );

    let (image_x_offset, image_y_offset) = (
        header.size_data.image_x_offset(),
        header.size_data.image_y_offset(),
    );

    if scale_x == 1 && scale_y == 1 {
        let skip_x = image_x_offset.saturating_sub(idwt_output.rect.x0);
        let skip_y = image_y_offset.saturating_sub(idwt_output.rect.y0);
        let dst_x = resolution_tile.rect.x0.saturating_sub(image_x_offset);
        let dst_y = resolution_tile.rect.y0.saturating_sub(image_y_offset);
        let image_width = header.size_data.image_width();
        let image_height = header.size_data.image_height();

        if single_tile
            && skip_x == 0
            && skip_y == 0
            && dst_x == 0
            && dst_y == 0
            && idwt_output.rect.width() == image_width
            && idwt_output.rect.height() == image_height
            && idwt_output.coefficients.len() == image_width as usize * image_height as usize
        {
            channel_data.container.try_swap_from_vec(
                &mut idwt_output.coefficients,
                image_width as usize * image_height as usize,
            )?;
            return Ok(());
        }

        let input_row_iter = idwt_output
            .coefficients
            .chunks_exact(idwt_output.rect.width() as usize)
            .skip(skip_y as usize)
            .take(idwt_output.rect.height() as usize);

        let output_row_iter = channel_data
            .container
            .chunks_exact_mut(header.size_data.image_width() as usize)
            .skip(resolution_tile.rect.y0.saturating_sub(image_y_offset) as usize);

        for (input_row, output_row) in input_row_iter.zip(output_row_iter) {
            cancel.check()?;

            let input_row = &input_row[skip_x as usize..];
            let output_row = &mut output_row
                [resolution_tile.rect.x0.saturating_sub(image_x_offset) as usize..]
                [..input_row.len()];

            output_row.copy_from_slice(input_row);
        }
    } else {
        let image_width = header.size_data.image_width();
        let image_height = header.size_data.image_height();

        let x_shrink_factor = header.size_data.x_shrink_factor;
        let y_shrink_factor = header.size_data.y_shrink_factor;

        let first_x = (tile.rect.x0 == header.size_data.image_area_x_offset)
            .then_some(resolution_tile.rect.x0);
        let first_y = (tile.rect.y0 == header.size_data.image_area_y_offset)
            .then_some(resolution_tile.rect.y0);

        for y in resolution_tile.rect.y0..resolution_tile.rect.y1 {
            cancel.check()?;

            let relative_y = (y - idwt_output.rect.y0) as usize;
            let reference_grid_y = if first_y == Some(y) {
                image_y_offset
            } else {
                (scale_y as u32 * y) / y_shrink_factor
            };
            let y_end = (scale_y as u32 * (y + 1)) / y_shrink_factor;

            for x in resolution_tile.rect.x0..resolution_tile.rect.x1 {
                let relative_x = (x - idwt_output.rect.x0) as usize;
                let reference_grid_x = if first_x == Some(x) {
                    image_x_offset
                } else {
                    (scale_x as u32 * x) / x_shrink_factor
                };
                let x_end = (scale_x as u32 * (x + 1)) / x_shrink_factor;

                let sample = idwt_output.coefficients
                    [relative_y * idwt_output.rect.width() as usize + relative_x];

                for x_position in u32::max(reference_grid_x, image_x_offset)
                    ..u32::min(x_end, image_width + image_x_offset)
                {
                    for y_position in u32::max(reference_grid_y, image_y_offset)
                        ..u32::min(y_end, image_height + image_y_offset)
                    {
                        let pos = (y_position - image_y_offset) as usize * image_width as usize
                            + (x_position - image_x_offset) as usize;

                        channel_data.container[pos] = sample;
                    }
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DecodeSettings, Image};
    use alloc::vec;

    /// Build a minimal raw J2K codestream (8-bit unsigned, Reversible 5/3, 0 decomp levels,
    /// 1 layer, 16x16 code-blocks) with caller-provided per-tile packet payloads.
    fn build_minimal_j2c(
        width: u32,
        height: u32,
        tile_w: u32,
        tile_h: u32,
        num_comps: u16,
        tile_packets: &[&[u8]],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        // SOC
        out.extend_from_slice(&[0xFF, 0x4F]);
        // SIZ
        let siz_len = 38 + 3 * num_comps;
        out.extend_from_slice(&[0xFF, 0x51]);
        out.extend_from_slice(&siz_len.to_be_bytes());
        out.extend_from_slice(&0_u16.to_be_bytes()); // Rsiz
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&0_u32.to_be_bytes()); // XOsiz
        out.extend_from_slice(&0_u32.to_be_bytes()); // YOsiz
        out.extend_from_slice(&tile_w.to_be_bytes());
        out.extend_from_slice(&tile_h.to_be_bytes());
        out.extend_from_slice(&0_u32.to_be_bytes()); // XTOsiz
        out.extend_from_slice(&0_u32.to_be_bytes()); // YTOsiz
        out.extend_from_slice(&num_comps.to_be_bytes());
        for _ in 0..num_comps {
            out.extend_from_slice(&[7, 1, 1]); // 8-bit unsigned, 1x1 subsampling
        }
        // COD
        out.extend_from_slice(&[0xFF, 0x52]);
        out.extend_from_slice(&12_u16.to_be_bytes());
        out.push(0); // Scod
        out.push(0); // LRCP
        out.extend_from_slice(&1_u16.to_be_bytes()); // 1 layer
        out.push(0); // no MCT
        out.push(0); // 0 decomp levels
        out.push(2); // cb width = 2^(2+2) = 16
        out.push(2); // cb height = 2^(2+2) = 16
        out.push(0); // cb style
        out.push(1); // Reversible 5/3
        // QCD (NoQuantization, 2 guard bits, LL0 exponent = 8)
        out.extend_from_slice(&[0xFF, 0x5C]);
        out.extend_from_slice(&4_u16.to_be_bytes());
        out.push(2 << 5);
        out.push(8 << 3);

        for (tile_idx, payload) in tile_packets.iter().enumerate() {
            let psot = (12 + 2 + payload.len()) as u32;
            out.extend_from_slice(&[0xFF, 0x90]); // SOT
            out.extend_from_slice(&10_u16.to_be_bytes());
            out.extend_from_slice(&(tile_idx as u16).to_be_bytes());
            out.extend_from_slice(&psot.to_be_bytes());
            out.push(0); // TPsot
            out.push(1); // TNsot
            out.extend_from_slice(&[0xFF, 0x93]); // SOD
            out.extend_from_slice(payload);
        }
        // EOC
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    #[test]
    fn multi_tile_and_reused_context_zero_skipped_code_blocks() {
        // Packet header 0xE2: non-zero=1, included=1, 0 missing bp=1, 1 pass=0, k=0, len=0b010 (2 bytes).
        // Body [0x00, 0x00] produces non-zero significant coefficients in the cleanup pass.
        let non_zero_pkt: &[u8] = &[0xE2, 0x00, 0x00];
        let zero_pkt: &[u8] = &[0x00];

        // 1) Multi-tile 16x8 image: Tile 0 (left 8x8) is non-zero; Tile 1 (right 8x8) is skipped.
        let multi_tile = build_minimal_j2c(16, 8, 8, 8, 1, &[non_zero_pkt, zero_pkt]);
        let img = Image::new(&multi_tile, &DecodeSettings::default()).unwrap();
        let mut ctx = DecoderContext::default();
        let decoded = img.decode(&mut ctx).unwrap();
        let samples = decoded.components()[0].samples();
        let mut left_nonzero = false;
        for y in 0..8 {
            for x in 0..8 {
                if (samples[y * 16 + x] - 128.0).abs() > 0.0 {
                    left_nonzero = true;
                }
            }
            for x in 8..16 {
                assert_eq!(
                    samples[y * 16 + x],
                    128.0,
                    "stale data leaked into skipped tile 1 at ({x}, {y})"
                );
            }
        }
        assert!(left_nonzero, "expected non-zero samples in tile 0");

        // 2) Reused DecoderContext across two single-tile images:
        //    Image A has non-zero coefficients; Image B has skipped code-blocks (all zeros).
        let img_a_bytes = build_minimal_j2c(8, 8, 8, 8, 1, &[non_zero_pkt]);
        let img_b_bytes = build_minimal_j2c(8, 8, 8, 8, 1, &[zero_pkt]);

        let img_a = Image::new(&img_a_bytes, &DecodeSettings::default()).unwrap();
        let img_b = Image::new(&img_b_bytes, &DecodeSettings::default()).unwrap();

        let mut reused_ctx = DecoderContext::default();
        let dec_a = img_a.decode(&mut reused_ctx).unwrap();
        assert!(
            dec_a.components()[0]
                .samples()
                .iter()
                .any(|&v| (v - 128.0).abs() > 0.0)
        );

        let dec_b_reused = img_b.decode(&mut reused_ctx).unwrap();
        let mut fresh_ctx = DecoderContext::default();
        let dec_b_fresh = img_b.decode(&mut fresh_ctx).unwrap();
        assert_eq!(
            dec_b_reused.components()[0].samples(),
            dec_b_fresh.components()[0].samples()
        );
        assert!(
            dec_b_reused.components()[0]
                .samples()
                .iter()
                .all(|&v| v == 128.0),
            "stale data leaked across reused DecoderContext"
        );

        // 3) Single-tile 3-component image: comp 0 non-zero, comp 1 skipped, comp 2 non-zero.
        let mut three_comp_pkt = Vec::new();
        three_comp_pkt.extend_from_slice(non_zero_pkt);
        three_comp_pkt.extend_from_slice(zero_pkt);
        three_comp_pkt.extend_from_slice(non_zero_pkt);
        let rgb_bytes = build_minimal_j2c(8, 8, 8, 8, 3, &[&three_comp_pkt]);
        let rgb_img = Image::new(&rgb_bytes, &DecodeSettings::default()).unwrap();
        let dec_rgb = rgb_img.decode(&mut reused_ctx).unwrap();
        assert!(
            dec_rgb.components()[0]
                .samples()
                .iter()
                .any(|&v| (v - 128.0).abs() > 0.0)
        );
        assert!(
            dec_rgb.components()[1]
                .samples()
                .iter()
                .all(|&v| v == 128.0),
            "stale data leaked into skipped component 1"
        );
        assert!(
            dec_rgb.components()[2]
                .samples()
                .iter()
                .any(|&v| (v - 128.0).abs() > 0.0)
        );
    }

    #[test]
    fn fused_mct_sign_shift_matches_unfused() {
        let len = 37;
        let p0: Vec<f32> = (0..len).map(|i| (i as f32 * 3.0) - 50.0).collect();
        let p1: Vec<f32> = (0..len).map(|i| (i as f32 * -2.0) + 30.0).collect();
        let p2: Vec<f32> = (0..len).map(|i| (i as f32 * 1.5) - 20.0).collect();

        // Construct a minimal 3-comp header via Image::new for both 5/3 and 9/7.
        for transform_byte in [0_u8, 1_u8] {
            let mut j2c = build_minimal_j2c(8, 8, 8, 8, 3, &[&[0x00, 0x00, 0x00]]);
            // Patch COD wavelet transform byte (0 = 9/7, 1 = 5/3).
            if let Some(pos) = j2c.windows(2).position(|w| w == [0xFF, 0x52]) {
                j2c[pos + 13] = transform_byte;
            }
            let img = Image::new(&j2c, &DecodeSettings::default()).unwrap();
            let make_comps = || {
                vec![
                    ComponentData {
                        container: SimdBuffer::try_new(p0.clone()).unwrap(),
                        bit_depth: 8,
                    },
                    ComponentData {
                        container: SimdBuffer::try_new(p1.clone()).unwrap(),
                        bit_depth: 8,
                    },
                    ComponentData {
                        container: SimdBuffer::try_new(p2.clone()).unwrap(),
                        bit_depth: 8,
                    },
                ]
            };

            let mut fused = make_comps();
            let mut unfused = make_comps();
            let cancel = Cancel(None);

            mct::apply_inverse(
                &mut fused,
                &img.header.component_infos,
                &img.header,
                Some([128.0, 128.0, 128.0]),
                cancel,
            )
            .unwrap();
            mct::apply_inverse(
                &mut unfused,
                &img.header.component_infos,
                &img.header,
                None,
                cancel,
            )
            .unwrap();
            apply_sign_shift(&mut unfused, &img.header.component_infos, cancel).unwrap();

            for c in 0..3 {
                for (a, b) in fused[c].samples().iter().zip(unfused[c].samples()) {
                    assert_eq!(a.to_bits(), b.to_bits());
                }
            }
        }
    }
}
