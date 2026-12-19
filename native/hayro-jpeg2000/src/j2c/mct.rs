use super::ComponentData;
use super::codestream::{ComponentInfo, Header, WaveletTransform};
use crate::cancel::{CHUNK, Cancel};
use crate::error::{ColorError, Result, bail, err};
use crate::math::{Level, Simd, dispatch, f32x8};

pub(crate) fn validate(
    components: &[ComponentData],
    component_infos: &[ComponentInfo],
    header: &Header,
) -> Result<Option<WaveletTransform>> {
    if components.len() < 3 {
        return if header.strict {
            err!(ColorError::Mct)
        } else {
            Ok(None)
        };
    }

    let transform = component_infos[0].wavelet_transform();

    if transform != component_infos[1].wavelet_transform()
        || component_infos[1].wavelet_transform() != component_infos[2].wavelet_transform()
    {
        bail!(ColorError::Mct);
    }

    if components[0].container.len() != components[1].container.len()
        || components[1].container.len() != components[2].container.len()
    {
        bail!(ColorError::Mct);
    }

    Ok(Some(transform))
}

pub(crate) fn apply_inverse(
    components: &mut [ComponentData],
    component_infos: &[ComponentInfo],
    header: &Header,
    sign_shift: Option<[f32; 3]>,
    cancel: Cancel<'_>,
) -> Result<bool> {
    let Some(transform) = validate(components, component_infos, header)? else {
        return Ok(false);
    };

    let (s, _) = components.split_at_mut(3);
    let [s0, s1, s2] = s else { unreachable!() };

    dispatch!(Level::new(), simd => {
        for ((c0, c1), c2) in s0
            .container
            .chunks_mut(CHUNK)
            .zip(s1.container.chunks_mut(CHUNK))
            .zip(s2.container.chunks_mut(CHUNK))
        {
            cancel.check()?;

            if let Some(offsets) = sign_shift {
                apply_inner_impl::<_, true>(simd, transform, c0, c1, c2, offsets);
            } else {
                apply_inner_impl::<_, false>(simd, transform, c0, c1, c2, [0.0; 3]);
            }
        }
        Ok::<(), crate::error::DecodeError>(())
    })?;

    Ok(true)
}

#[inline(always)]
fn apply_inner_impl<S: Simd, const ADD_SHIFT: bool>(
    simd: S,
    transform: WaveletTransform,
    s0: &mut [f32],
    s1: &mut [f32],
    s2: &mut [f32],
    offsets: [f32; 3],
) {
    let off0 = f32x8::splat(simd, offsets[0]);
    let off1 = f32x8::splat(simd, offsets[1]);
    let off2 = f32x8::splat(simd, offsets[2]);

    match transform {
        WaveletTransform::Irreversible97 => {
            let c_cr_r = f32x8::splat(simd, 1.402);
            let c_cr_g = f32x8::splat(simd, -0.71414);
            let c_cb_g = f32x8::splat(simd, -0.34413);
            let c_cb_b = f32x8::splat(simd, 1.772);

            for ((y0, y1), y2) in s0
                .as_chunks_mut::<8>()
                .0
                .iter_mut()
                .zip(s1.as_chunks_mut::<8>().0)
                .zip(s2.as_chunks_mut::<8>().0)
            {
                let y_0 = f32x8::from_slice(simd, y0);
                let y_1 = f32x8::from_slice(simd, y1);
                let y_2 = f32x8::from_slice(simd, y2);

                let i0 = y_2.mul_add(c_cr_r, y_0);
                let i1 = y_2.mul_add(c_cr_g, y_1.mul_add(c_cb_g, y_0));
                let i2 = y_1.mul_add(c_cb_b, y_0);

                if ADD_SHIFT {
                    (i0 + off0).store(y0);
                    (i1 + off1).store(y1);
                    (i2 + off2).store(y2);
                } else {
                    i0.store(y0);
                    i1.store(y1);
                    i2.store(y2);
                }
            }
        }
        WaveletTransform::Reversible53 => {
            for ((y0, y1), y2) in s0
                .as_chunks_mut::<8>()
                .0
                .iter_mut()
                .zip(s1.as_chunks_mut::<8>().0)
                .zip(s2.as_chunks_mut::<8>().0)
            {
                let y_0 = f32x8::from_slice(simd, y0);
                let y_1 = f32x8::from_slice(simd, y1);
                let y_2 = f32x8::from_slice(simd, y2);

                let i1 = y_0 - ((y_2 + y_1) * 0.25).floor();
                let i0 = y_2 + i1;
                let i2 = y_1 + i1;

                if ADD_SHIFT {
                    (i0 + off0).store(y0);
                    (i1 + off1).store(y1);
                    (i2 + off2).store(y2);
                } else {
                    i0.store(y0);
                    i1.store(y1);
                    i2.store(y2);
                }
            }
        }
    }
}
