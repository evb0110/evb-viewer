//! The binary-tree context store for variable-length integers, `NumContext`.

use super::*;

// ────────────────────────────────────────────────────────────────────────────
// NumContext: binary-tree arena for variable-length integer decoding
// ────────────────────────────────────────────────────────────────────────────

/// Single node in the binary-tree context arena.
///
/// Packing `left`, `right`, and packed `(PROB[state] << 8) | state` into three
/// `u32`s keeps the exact same 12-byte footprint (replacing 3 bytes of padding)
/// while eliminating the dependent `PROB[state]` lookup on every decoded bit.
#[derive(Clone, Copy)]
pub(crate) struct NumNode {
    pub(crate) left: u32,
    pub(crate) right: u32,
    pub(crate) ctx: u32,
}

const EMPTY_NODE: NumNode = NumNode {
    left: 0,
    right: 0,
    ctx: INIT_CTX_ENTRY,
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

    /// Forget everything learned, as record 9 asks after the start of an image.
    pub(crate) fn reset(&mut self) {
        self.nodes.clear();
        self.nodes.extend([EMPTY_NODE; 2]);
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

/// Decode a variable-length integer in the range `[low, high]` using ZP
/// with a binary-tree context store.
#[inline(never)]
pub(super) fn decode_num(zp: &mut ZpDecoder<'_>, ctx: &mut NumContext, low: i32, high: i32) -> i32 {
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
            let slot = &mut ctx.nodes[node].ctx;
            let entry = *slot;
            let z = a + (entry >> 8);
            if z <= fence {
                a = z;
                (entry & 1) != 0
            } else {
                let packed = decode_slow_packed(zp, a, slot, z);
                a = ((packed >> 16) & 0xffff) as u32;
                fence = (packed >> 32) as u32;
                (packed & 1) != 0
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
