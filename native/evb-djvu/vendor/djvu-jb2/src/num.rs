//! The binary-tree context store for variable-length integers, `NumContext`.

use super::*;

// ────────────────────────────────────────────────────────────────────────────
// NumContext: binary-tree arena for variable-length integer decoding
// ────────────────────────────────────────────────────────────────────────────

/// Single node in the binary-tree context arena.
///
/// Packing `left`, `right`, and `ctx` into one struct keeps all three fields
/// in a single cache line and reduces heap allocations per `NumContext` by 3x.
#[derive(Clone, Copy)]
pub(crate) struct NumNode {
    pub(crate) left: u32,
    pub(crate) right: u32,
    pub(crate) ctx: u8,
}

const EMPTY_NODE: NumNode = NumNode {
    left: 0,
    right: 0,
    ctx: 0,
};

/// Binary-tree context store used to encode/decode variable-length integers
/// with ZP.
///
/// Each node in the tree holds one adaptive ZP context byte. Nodes are
/// allocated lazily as the coder traverses the tree. Shared between the
/// decoder (this module) and the `std`-only [`encode`] module.
pub(crate) struct NumContext {
    pub(crate) nodes: Vec<NumNode>,
}

impl NumContext {
    pub(crate) fn new() -> Self {
        // Index 0 = unused sentinel; index 1 = root.
        let mut nodes = Vec::with_capacity(16);
        nodes.push(EMPTY_NODE);
        nodes.push(EMPTY_NODE);
        NumContext { nodes }
    }

    #[inline(always)]
    pub(crate) fn root(&self) -> usize {
        1
    }

    #[inline(always)]
    pub(crate) fn get_left(&mut self, node: usize) -> usize {
        let child = self.nodes[node].left;
        if child == 0 {
            let idx = self.nodes.len() as u32;
            self.nodes.push(EMPTY_NODE);
            self.nodes[node].left = idx;
            idx as usize
        } else {
            child as usize
        }
    }

    #[inline(always)]
    pub(crate) fn get_right(&mut self, node: usize) -> usize {
        let child = self.nodes[node].right;
        if child == 0 {
            let idx = self.nodes.len() as u32;
            self.nodes.push(EMPTY_NODE);
            self.nodes[node].right = idx;
            idx as usize
        } else {
            child as usize
        }
    }
}

#[cold]
#[inline(never)]
fn decode_slow_u8(
    zp: &mut ZpDecoder<'_>,
    a: &mut u32,
    fence: &mut u32,
    ctx_byte: &mut u8,
    z: u32,
) -> bool {
    use djvu_zp::tables::{LPS_NEXT, MPS_NEXT, THRESHOLD};

    let a_val = *a;
    let state = *ctx_byte as usize;
    let mps_bit = state & 1;
    let boundary = 0x6000u32 + ((a_val + z) >> 2);
    let z_clamped = z.min(boundary);
    if z_clamped > zp.c {
        let complement = 0x10000u32 - z_clamped;
        let a_new = (a_val + complement) & 0xffff;
        let c_new = (zp.c + complement) & 0xffff;
        *ctx_byte = LPS_NEXT[state];
        let shift = (a_new as u16).leading_ones();
        zp.bit_count -= shift as i32;
        *a = (a_new << shift) & 0xffff;
        let mask = (1u32 << (shift & 31)).wrapping_sub(1);
        zp.c = ((c_new << shift) | (zp.bit_buf >> (zp.bit_count as u32 & 31)) & mask) & 0xffff;
        if zp.bit_count < 16 {
            zp_refill(zp);
        }
        *fence = zp.c.min(0x7fff);
        (1 - mps_bit) != 0
    } else {
        if a_val >= THRESHOLD[state] as u32 {
            *ctx_byte = MPS_NEXT[state];
        }
        zp.bit_count -= 1;
        *a = (z_clamped << 1) & 0xffff;
        zp.c = ((zp.c << 1) | (zp.bit_buf >> (zp.bit_count as u32 & 31)) & 1) & 0xffff;
        if zp.bit_count < 16 {
            zp_refill(zp);
        }
        *fence = zp.c.min(0x7fff);
        mps_bit != 0
    }
}

/// Decode a variable-length integer in the range `[low, high]` using ZP
/// with a binary-tree context store.
#[inline(never)]
pub(super) fn decode_num(zp: &mut ZpDecoder<'_>, ctx: &mut NumContext, low: i32, high: i32) -> i32 {
    use djvu_zp::tables::PROB;

    let mut a = zp.a;
    let mut fence = zp.fence;

    let mut low = low;
    let mut high = high;
    let mut negative = false;
    let mut cutoff: i32 = 0;
    let mut phase: u32 = 1;
    let mut range: u32 = 0xffff_ffff;
    let mut node = ctx.root();

    while range != 1 {
        let decision = if low >= cutoff {
            true
        } else if high >= cutoff {
            let state = ctx.nodes[node].ctx as usize;
            let z = a + PROB[state] as u32;
            if z <= fence {
                a = z;
                (state & 1) != 0
            } else {
                decode_slow_u8(zp, &mut a, &mut fence, &mut ctx.nodes[node].ctx, z)
            }
        } else {
            false
        };

        node = if decision {
            ctx.get_right(node)
        } else {
            ctx.get_left(node)
        };

        match phase {
            1 => {
                negative = !decision;
                if negative {
                    let temp = -low - 1;
                    low = -high - 1;
                    high = temp;
                }
                phase = 2;
                cutoff = 1;
            }
            2 => {
                if !decision {
                    phase = 3;
                    range = ((cutoff + 1) / 2) as u32;
                    if range == 1 {
                        // range is already 1; set cutoff to 0 to terminate the loop.
                        cutoff = 0;
                    } else {
                        cutoff -= (range / 2) as i32;
                    }
                } else {
                    cutoff = cutoff * 2 + 1;
                }
            }
            3 => {
                range /= 2;
                if range == 0 {
                    range = 1;
                }
                if range != 1 {
                    if !decision {
                        cutoff -= (range / 2) as i32;
                    } else {
                        cutoff += (range / 2) as i32;
                    }
                } else if !decision {
                    cutoff -= 1;
                }
            }
            _ => {
                // Unreachable: phase cycles through 1, 2, 3 only.
                // Use a saturating decrement to keep range moving toward 1.
                range = range.saturating_sub(1);
            }
        }
    }

    zp.a = a;
    zp.fence = fence;

    if negative { -cutoff - 1 } else { cutoff }
}
