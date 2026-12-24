//! One repeated-edge texel around a page raster, without moving its logical grid.
pub(super) fn pad_bgra(width: u32, height: u32, mut bytes: Vec<u8>) -> Option<(u32, u32, Vec<u8>)> {
    if width == 0 || height == 0 {
        return None;
    }
    let (out_w, out_h) = (width.checked_add(2)?, height.checked_add(2)?);
    let row = usize::try_from(width).ok()?.checked_mul(4)?;
    let stride = usize::try_from(out_w).ok()?.checked_mul(4)?;
    let rows = usize::try_from(height).ok()?;
    let len = stride.checked_mul(usize::try_from(out_h).ok()?)?;
    if bytes.len() != row.checked_mul(rows)? {
        return None;
    }
    bytes.try_reserve_exact(len - bytes.len()).ok()?;
    bytes.resize(len, 0);
    // Move last row first so no unconsumed source bytes are overwritten.
    for y in (0..rows).rev() {
        let src = y * row;
        let dst = (y + 1) * stride + 4;
        bytes.copy_within(src..src + row, dst);
        bytes.copy_within(dst..dst + 4, dst - 4);
        let end = dst + row;
        bytes.copy_within(end - 4..end, end);
    }
    bytes.copy_within(stride..2 * stride, 0);
    bytes.copy_within(rows * stride..(rows + 1) * stride, (rows + 1) * stride);
    Some((out_w, out_h, bytes))
}

pub(super) fn outer_axis(origin: f32, length: f32, inner: u32) -> (f32, f32) {
    let d = length / inner as f32;
    (origin - d, length + 2.0 * d)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn border_repeats_edges_and_corners_without_changing_inner_bgra() {
        for (w, h) in [(1, 1), (2, 3), (3, 2), (512, 512)] {
            let pixels: Vec<u8> = (0..w * h * 4).map(|i| (i % 251) as u8).collect();
            let (pw, ph, padded) = pad_bgra(w, h, pixels.clone()).unwrap();
            assert_eq!((pw, ph), (w + 2, h + 2));
            for y in 0..ph {
                for x in 0..pw {
                    let src = (y.saturating_sub(1).min(h - 1) * w + x.saturating_sub(1).min(w - 1))
                        as usize
                        * 4;
                    let dst = (y * pw + x) as usize * 4;
                    assert_eq!(&padded[dst..dst + 4], &pixels[src..src + 4]);
                }
            }
        }
        assert!(pad_bgra(0, 1, Vec::new()).is_none());
        assert!(pad_bgra(2, 2, vec![0; 15]).is_none());
        assert!(pad_bgra(u32::MAX, 1, Vec::new()).is_none());
    }

    // CPU linear sampling of the pinned GPUI sub-rectangle arithmetic,
    // not a GPU screenshot. Atlas neighbors have a different color.
    fn sample(atlas: &[[f64; 4]], width: usize, x: f64, y: f64) -> [f64; 4] {
        let (x, y) = (x - 0.5, y - 0.5);
        let (ix, iy) = (x.floor() as usize, y.floor() as usize);
        let (fx, fy) = (x.fract(), y.fract());
        std::array::from_fn(|c| {
            atlas[iy * width + ix][c] * (1. - fx) * (1. - fy)
                + atlas[iy * width + ix + 1][c] * fx * (1. - fy)
                + atlas[(iy + 1) * width + ix][c] * (1. - fx) * fy
                + atlas[(iy + 1) * width + ix + 1][c] * fx * fy
        })
    }
    #[test]
    fn padded_atlas_samples_stay_inside_two_uniform_neighbor_tiles_at_all_zoom_scales() {
        let (w, h) = (16u32, 12u32);
        for color in [[240u8, 240, 240, 255], [10, 20, 30, 255]] {
            let pixels = color.repeat((w * h) as usize);
            let (pw, ph, padded) = pad_bgra(w, h, pixels.clone()).unwrap();
            let wanted = color.map(f64::from);
            for (tw, th, bytes, border) in [(w, h, pixels, 0u32), (pw, ph, padded, 1)] {
                let atlas_w = (2 * tw + 4) as usize;
                let mut atlas = vec![[255., 0., 190., 255.]; atlas_w * (th + 4) as usize];
                for tile in 0..2u32 {
                    for y in 0..th {
                        for x in 0..tw {
                            let src = ((y * tw + x) * 4) as usize;
                            let dst = (y + 2) as usize * atlas_w + (tile * tw + x + 2) as usize;
                            atlas[dst] = std::array::from_fn(|c| f64::from(bytes[src + c]));
                        }
                    }
                }
                let mut baseline_bleed = false;
                for scale in [0.37f32, 1.7, 3.3] {
                    for tile in 0..2u32 {
                        let left = 0.27 + tile as f32 * w as f32 * scale;
                        let top = 0.41f32;
                        let (iw, ih) = (w as f32 * scale, h as f32 * scale);
                        let ((ox, ow), (oy, oh)) = if border == 1 {
                            (outer_axis(left, iw, w), outer_axis(top, ih, h))
                        } else {
                            ((left, iw), (top, ih))
                        };
                        let sub_x = ((left - ox) / ow * tw as f32).round() as u32;
                        let sub_y = ((top - oy) / oh * th as f32).round() as u32;
                        let sub_w = (iw / ow * tw as f32).round() as u32;
                        let sub_h = (ih / oh * th as f32).round() as u32;
                        assert_eq!((sub_x, sub_y, sub_w, sub_h), (border, border, w, h));
                        let dw = ((left + iw).round() - left.round()) as usize;
                        let dh = ((top + ih).round() - top.round()) as usize;
                        for y in 0..dh {
                            for x in 0..dw {
                                let sx = f64::from(2 + tile * tw + sub_x)
                                    + (x as f64 + 0.5) / dw as f64 * f64::from(sub_w);
                                let sy = f64::from(2 + sub_y)
                                    + (y as f64 + 0.5) / dh as f64 * f64::from(sub_h);
                                let pixel = sample(&atlas, atlas_w, sx, sy);
                                let clean =
                                    pixel.iter().zip(wanted).all(|(a, b)| (*a - b).abs() < 1e-8);
                                if border == 1 {
                                    assert!(clean, "{scale} tile {tile}: {pixel:?}");
                                } else {
                                    baseline_bleed |= !clean;
                                }
                            }
                        }
                    }
                }
                if border == 0 {
                    assert!(
                        baseline_bleed,
                        "unbordered control must exhibit foreign color"
                    );
                }
            }
        }
    }
}
