// INITDEC, BYTEIN and DECODE follow the T.88 Annex G variant.
//
// `a` and table `qe` values are pre-shifted left by 16 bits.
// `c` is a 64-bit shift register whose top 32 bits mirror the standard 32-bit C
// register (`c_hi = (c >> 32) as u32`, with the 16-bit comparison window in
// bits 48..64) and whose bottom 32 bits buffer up to 4 lookahead bytes.
//
// Invariant: `ct >= 16` before every `decode()` call, so renormalization
// (`need = new_a.leading_zeros() <= 15`) never loops and never underflows `ct`.
//
// Hot state `(a, c, ct)` is split into `MqRegs` (`Copy`) so tight bitplane
// loops keep it in local registers without aliasing slice writes.
#[derive(Copy, Clone)]
pub(crate) struct MqRegs {
    pub(crate) c: u64,
    pub(crate) a: u32,
    pub(crate) ct: u32,
}

pub(crate) struct MqSource<'a> {
    data: &'a [u8],
    ptr: usize,
    cur_byte: u8,
}

impl<'a> MqSource<'a> {
    #[inline(never)]
    #[cold]
    pub(crate) fn refill(&mut self, regs: &mut MqRegs) {
        while regs.ct < 16 {
            if self.cur_byte != 0xFF
                && let Some(chunk) = self.data.get(self.ptr..self.ptr + 4)
            {
                let w = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let inv = !w;
                // SWAR check: zero iff none of the 4 bytes is 0xFF.
                if (inv.wrapping_sub(0x0101_0101) & w & 0x8080_8080) == 0 {
                    regs.c = regs.c.wrapping_add((inv as u64) << (16 - regs.ct));
                    regs.ct += 32;
                    self.ptr += 4;
                    self.cur_byte = chunk[3];
                    return;
                }
            }
            self.read_one_byte(regs);
        }
    }

    #[inline(always)]
    fn read_one_byte(&mut self, regs: &mut MqRegs) {
        if self.cur_byte == 0xFF {
            let b1 = self.data.get(self.ptr).copied().unwrap_or(0xFF);
            if b1 > 0x8F {
                regs.ct += 8;
            } else {
                self.ptr += 1;
                self.cur_byte = b1;
                let delta = (0xFE00_i64 - ((b1 as i64) << 9)) << (32 - regs.ct);
                regs.c = regs.c.wrapping_add(delta as u64);
                regs.ct += 7;
            }
        } else {
            let next = self.data.get(self.ptr).copied().unwrap_or(0xFF);
            self.ptr += 1;
            self.cur_byte = next;
            let delta = ((0xFF - next) as u64) << (40 - regs.ct);
            regs.c = regs.c.wrapping_add(delta);
            regs.ct += 8;
        }
    }
}

impl MqRegs {
    /// 100% branchless MQ decision decode (only branches on rare `ct < 16` refill).
    #[inline(always)]
    pub(crate) fn decode(
        &mut self,
        src: &mut MqSource<'_>,
        context: &mut ArithmeticDecoderContext,
    ) -> u32 {
        let raw_ctx = context.0;
        let s = (raw_ctx & 0x7F) as usize;
        let entry = MQ_STATES[s];
        let a = self.a.wrapping_sub(entry.qe);
        let c_hi = (self.c >> 32) as u32;

        let is_lps = c_hi >= a;
        let lps_mask = (is_lps as u32).wrapping_neg();
        let need_renorm = is_lps | ((a as i32) >= 0);
        let new_a = (a & !lps_mask) | (entry.qe & lps_mask);
        self.c = self.c.wrapping_sub(((a & lps_mask) as u64) << 32);

        let cond = a < entry.qe;
        let flip = cond ^ is_lps;
        let d = ((s as u32) & 1) ^ (flip as u32);
        let next_ctx = if flip { entry.nlps } else { entry.nmps };
        context.0 = if need_renorm { next_ctx } else { raw_ctx };

        let need = new_a.leading_zeros();
        self.a = new_a << need;
        self.c <<= need;
        self.ct -= need;
        if self.ct < 16 {
            src.refill(self);
        }
        d
    }

    /// Decode a bit when the MPS-no-renorm path is strongly predicted (e.g., RL ctx 17).
    #[inline(always)]
    pub(crate) fn decode_predict_mps(
        &mut self,
        src: &mut MqSource<'_>,
        context: &mut ArithmeticDecoderContext,
    ) -> u32 {
        let raw_ctx = context.0;
        let s = (raw_ctx & 0x7F) as usize;
        let entry = MQ_STATES[s];
        let a = self.a.wrapping_sub(entry.qe);
        let c_hi = (self.c >> 32) as u32;

        if c_hi < a && (a as i32) < 0 {
            self.a = a;
            return (s & 1) as u32;
        }

        let is_lps = c_hi >= a;
        let lps_mask = (is_lps as u32).wrapping_neg();
        let new_a = (a & !lps_mask) | (entry.qe & lps_mask);
        self.c = self.c.wrapping_sub(((a & lps_mask) as u64) << 32);

        let cond = a < entry.qe;
        let flip = cond ^ is_lps;
        let d = ((s as u32) & 1) ^ (flip as u32);
        context.0 = if flip { entry.nlps } else { entry.nmps };

        let need = new_a.leading_zeros();
        self.a = new_a << need;
        self.c <<= need;
        self.ct -= need;
        if self.ct < 16 {
            src.refill(self);
        }
        d
    }

    /// Specialized decode for uniform context 18 (`qe = 0x5601 << 16`, `mps = 0`, state immutable).
    #[inline(always)]
    pub(crate) fn decode_uniform(&mut self, src: &mut MqSource<'_>) -> u32 {
        const UNIFORM_QE: u32 = 0x5601 << 16;

        let a = self.a.wrapping_sub(UNIFORM_QE);
        let c_hi = (self.c >> 32) as u32;

        let is_lps = c_hi >= a;
        let lps_mask = (is_lps as u32).wrapping_neg();
        let new_a = (a & !lps_mask) | (UNIFORM_QE & lps_mask);
        self.c = self.c.wrapping_sub(((a & lps_mask) as u64) << 32);

        let d = ((a < UNIFORM_QE) ^ is_lps) as u32;

        let need = new_a.leading_zeros();
        self.a = new_a << need;
        self.c <<= need;
        self.ct -= need;
        if self.ct < 16 {
            src.refill(self);
        }
        d
    }
}

pub(crate) struct ArithmeticDecoder<'a> {
    pub(crate) regs: MqRegs,
    pub(crate) src: MqSource<'a>,
}

impl<'a> ArithmeticDecoder<'a> {
    #[inline]
    pub(crate) fn new(data: &'a [u8]) -> Self {
        let cur_byte = data.first().copied().unwrap_or(0xFF);
        let ptr = usize::from(!data.is_empty());
        let mut regs = MqRegs {
            c: ((cur_byte as u64) ^ 0xFF) << 48,
            a: 0x8000_0000,
            ct: 0,
        };
        let mut src = MqSource {
            data,
            ptr,
            cur_byte,
        };

        src.read_one_byte(&mut regs);
        regs.c <<= 7;
        regs.ct -= 7;
        src.refill(&mut regs);

        ArithmeticDecoder { regs, src }
    }

    #[inline(always)]
    pub(crate) fn read_bit(&mut self, context: &mut ArithmeticDecoderContext) -> u32 {
        self.regs.decode(&mut self.src, context)
    }
}

/// Packed MQ context state: `(qe_index << 1) | mps`, always in `0..94`.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct ArithmeticDecoderContext(u8);

impl ArithmeticDecoderContext {
    #[inline(always)]
    pub(crate) fn reset(&mut self) {
        self.0 = 0;
    }

    #[inline(always)]
    pub(crate) fn reset_with_index(&mut self, index: u8) {
        self.0 = index << 1;
    }
}

#[derive(Debug, Clone, Copy)]
struct MqState {
    qe: u32,
    nmps: u8,
    nlps: u8,
}

const RAW_QE: [(u32, u8, u8, bool); 47] = [
    (0x5601, 1, 1, true),
    (0x3401, 2, 6, false),
    (0x1801, 3, 9, false),
    (0x0AC1, 4, 12, false),
    (0x0521, 5, 29, false),
    (0x0221, 38, 33, false),
    (0x5601, 7, 6, true),
    (0x5401, 8, 14, false),
    (0x4801, 9, 14, false),
    (0x3801, 10, 14, false),
    (0x3001, 11, 17, false),
    (0x2401, 12, 18, false),
    (0x1C01, 13, 20, false),
    (0x1601, 29, 21, false),
    (0x5601, 15, 14, true),
    (0x5401, 16, 14, false),
    (0x5101, 17, 15, false),
    (0x4801, 18, 16, false),
    (0x3801, 19, 17, false),
    (0x3401, 20, 18, false),
    (0x3001, 21, 19, false),
    (0x2801, 22, 19, false),
    (0x2401, 23, 20, false),
    (0x2201, 24, 21, false),
    (0x1C01, 25, 22, false),
    (0x1801, 26, 23, false),
    (0x1601, 27, 24, false),
    (0x1401, 28, 25, false),
    (0x1201, 29, 26, false),
    (0x1101, 30, 27, false),
    (0x0AC1, 31, 28, false),
    (0x09C1, 32, 29, false),
    (0x08A1, 33, 30, false),
    (0x0521, 34, 31, false),
    (0x0441, 35, 32, false),
    (0x02A1, 36, 33, false),
    (0x0221, 37, 34, false),
    (0x0141, 38, 35, false),
    (0x0111, 39, 36, false),
    (0x0085, 40, 37, false),
    (0x0049, 41, 38, false),
    (0x0025, 42, 39, false),
    (0x0015, 43, 40, false),
    (0x0009, 44, 41, false),
    (0x0005, 45, 42, false),
    (0x0001, 45, 43, false),
    (0x5601, 46, 46, false),
];

const fn build_mq_states() -> [MqState; 128] {
    let mut table = [MqState {
        qe: 0x5601 << 16,
        nmps: 92,
        nlps: 92,
    }; 128];
    let mut i = 0;
    while i < 47 {
        let (qe, nmps, nlps, sw) = RAW_QE[i];
        let mut mps = 0u8;
        while mps < 2 {
            table[i * 2 + mps as usize] = MqState {
                qe: qe << 16,
                nmps: (nmps << 1) | mps,
                nlps: (nlps << 1) | (mps ^ (sw as u8)),
            };
            mps += 1;
        }
        i += 1;
    }
    table
}

static MQ_STATES: [MqState; 128] = build_mq_states();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_uniform_matches_decode_ctx18() {
        let data: [u8; 64] = core::array::from_fn(|i| match i {
            5 => 0xFF,
            6 => 0x00,
            17 => 0xFF,
            18 => 0x8F,
            31 => 0xFF,
            32 => 0x90,
            _ => ((i as u32 * 97 + 13) & 0xFF) as u8,
        });

        let mut d_ref = ArithmeticDecoder::new(&data);
        let mut d_opt = ArithmeticDecoder::new(&data);
        let mut ctx18 = ArithmeticDecoderContext::default();
        ctx18.reset_with_index(46);

        for step in 0..512 {
            let b_ref = d_ref.regs.decode(&mut d_ref.src, &mut ctx18);
            let b_opt = d_opt.regs.decode_uniform(&mut d_opt.src);
            assert_eq!(b_opt, b_ref, "bit mismatch at step {step}");
            assert_eq!(d_opt.regs.a, d_ref.regs.a);
            assert_eq!(d_opt.regs.c, d_ref.regs.c);
            assert_eq!(d_opt.regs.ct, d_ref.regs.ct);
        }
    }
}
