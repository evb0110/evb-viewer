/// Padded to 128 entries so indexing by `packed & PACKED_MASK` proves every
/// lookup in-bounds without runtime panic branches or `unsafe`. Each valid T.88
/// MQ context byte holds `(state << 1) | mps` with `state in 0..=46` and
/// `mps in 0..=1`; padding entries mirror state 46.
const PACKED_MASK: u8 = 0x7f;

#[derive(Clone, Copy)]
struct PackedState {
    qe: u16,
    nmps_packed: u8,
    nlps_packed: u8,
}

impl PackedState {
    const fn from_base(qe: u16, nmps: u8, nlps: u8, switch: bool, mps: u8) -> Self {
        let lps_mps = if switch { mps ^ 1 } else { mps };
        Self {
            qe,
            nmps_packed: (nmps << 1) | mps,
            nlps_packed: (nlps << 1) | lps_mps,
        }
    }
}

const BASE_STATES: [(u16, u8, u8, bool); 47] = [
    (0x5601, 1, 1, true),
    (0x3401, 2, 6, false),
    (0x1801, 3, 9, false),
    (0x0ac1, 4, 12, false),
    (0x0521, 5, 29, false),
    (0x0221, 38, 33, false),
    (0x5601, 7, 6, true),
    (0x5401, 8, 14, false),
    (0x4801, 9, 14, false),
    (0x3801, 10, 14, false),
    (0x3001, 11, 17, false),
    (0x2401, 12, 18, false),
    (0x1c01, 13, 20, false),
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
    (0x1c01, 25, 22, false),
    (0x1801, 26, 23, false),
    (0x1601, 27, 24, false),
    (0x1401, 28, 25, false),
    (0x1201, 29, 26, false),
    (0x1101, 30, 27, false),
    (0x0ac1, 31, 28, false),
    (0x09c1, 32, 29, false),
    (0x08a1, 33, 30, false),
    (0x0521, 34, 31, false),
    (0x0441, 35, 32, false),
    (0x02a1, 36, 33, false),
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

/// Compact 512-byte table indexed directly by `packed & 0x7f` (no shift, no
/// `switch` branch, no next-byte repacking).
const PACKED_STATES: [PackedState; 128] = {
    let mut table = [PackedState::from_base(0x5601, 46, 46, false, 0); 128];
    let mut i = 0;
    while i < 64 {
        let base_idx = if i < BASE_STATES.len() { i } else { 46 };
        let (qe, nmps, nlps, switch) = BASE_STATES[base_idx];
        table[i * 2] = PackedState::from_base(qe, nmps, nlps, switch, 0);
        table[i * 2 + 1] = PackedState::from_base(qe, nmps, nlps, switch, 1);
        i += 1;
    }
    table
};

/// Reciprocal `floor(2^32 / qe) + 1` per MQ state (0 when `qe == 1`) for exact
/// division of `n <= 0x7fff` in constant-context run loops without `udiv`.
const INV_QE_TABLE: [u32; 64] = {
    let mut table = [0u32; 64];
    let mut i = 0;
    while i < 64 {
        let base_idx = if i < BASE_STATES.len() { i } else { 46 };
        let qe = BASE_STATES[base_idx].0 as u64;
        table[i] = if qe <= 1 {
            0
        } else {
            (((1u64 << 32) / qe) + 1) as u32
        };
        i += 1;
    }
    table
};

/// Exact `n / qe` for all `n <= 0x7fff` without hardware division.
#[inline(always)]
fn div_by_qe(n: u32, state_idx: usize, qe: u32) -> u32 {
    if qe == 1 {
        n
    } else {
        (u64::from(n).wrapping_mul(u64::from(INV_QE_TABLE[state_idx])) >> 32) as u32
    }
}

pub(crate) struct Encoder {
    a: u32,
    c: u32,
    ct: u8,
    buffered_byte: u8,
    has_buffered_byte: bool,
    output: Vec<u8>,
    #[cfg(test)]
    carried_fe: bool,
}

impl Encoder {
    pub(crate) fn new() -> Self {
        Self {
            a: 0x8000,
            c: 0,
            ct: 12,
            buffered_byte: 0,
            has_buffered_byte: false,
            output: Vec::with_capacity(4096),
            #[cfg(test)]
            carried_fe: false,
        }
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn encode(&mut self, contexts: &mut [u8], context: usize, bit: u8) {
        self.encode_entry(&mut contexts[context], bit);
    }

    #[inline(always)]
    pub(crate) fn encode_u16(&mut self, contexts: &mut [u8; 65536], context: u16, bit: u8) {
        self.encode_entry(&mut contexts[usize::from(context)], bit);
    }

    #[inline(always)]
    fn encode_entry(&mut self, entry: &mut u8, bit: u8) {
        let packed = *entry;
        let state = PACKED_STATES[usize::from(packed & PACKED_MASK)];
        let qe = u32::from(state.qe);
        let a_sub = self.a.wrapping_sub(qe);
        if ((a_sub & 0x8000) != 0) & (bit == (packed & 1)) {
            self.a = a_sub;
            self.c = self.c.wrapping_add(qe);
            return;
        }
        let is_mps = bit == (packed & 1);
        let a_lt_qe = a_sub < qe;
        let use_a_sub = is_mps != a_lt_qe;
        let a = if use_a_sub { a_sub } else { qe };
        if use_a_sub {
            self.c = self.c.wrapping_add(qe);
        }
        *entry = if is_mps {
            state.nmps_packed
        } else {
            state.nlps_packed
        };
        let shift = a.leading_zeros().wrapping_sub(16) as u8;
        if shift < self.ct {
            self.a = a << shift;
            self.c <<= shift;
            self.ct = self.ct.wrapping_sub(shift);
        } else {
            self.a = a;
            self.renormalize_slow(shift);
        }
    }

    /// Encodes 8 pixels of one byte while keeping `a`, `c`, and `ct` in registers.
    #[inline(always)]
    pub(crate) fn encode_byte(
        &mut self,
        contexts: &mut [u8; 65536],
        mut ctx: u16,
        mut cur: u8,
        next_c1: u8,
        next_c2: u8,
    ) -> u16 {
        let mut a = self.a;
        let mut c = self.c;
        let mut ct = self.ct;
        let mut n1 = u16::from(next_c1) << 4;
        let mut n2 = next_c2;
        for _ in 0..8 {
            let bit = cur >> 7;
            let entry = &mut contexts[usize::from(ctx)];
            let packed = *entry;
            let state = PACKED_STATES[usize::from(packed & PACKED_MASK)];
            let qe = u32::from(state.qe);
            let a_sub = a.wrapping_sub(qe);
            if ((a_sub & 0x8000) != 0) & (bit == (packed & 1)) {
                a = a_sub;
                c = c.wrapping_add(qe);
            } else {
                let is_mps = bit == (packed & 1);
                let a_lt_qe = a_sub < qe;
                let use_a_sub = is_mps != a_lt_qe;
                let a_next = if use_a_sub { a_sub } else { qe };
                if use_a_sub {
                    c = c.wrapping_add(qe);
                }
                *entry = if is_mps {
                    state.nmps_packed
                } else {
                    state.nlps_packed
                };
                let shift = a_next.leading_zeros().wrapping_sub(16) as u8;
                if shift < ct {
                    a = a_next << shift;
                    c <<= shift;
                    ct = ct.wrapping_sub(shift);
                } else {
                    self.a = a_next;
                    self.c = c;
                    self.ct = ct;
                    self.renormalize_slow(shift);
                    a = self.a;
                    c = self.c;
                    ct = self.ct;
                }
            }
            ctx = ((ctx << 1) & 0xf7ee)
                | (n1 & 0x0800)
                | u16::from((n2 >> 3) & 0x10)
                | u16::from(bit);
            cur <<= 1;
            n1 <<= 1;
            n2 <<= 1;
        }
        self.a = a;
        self.c = c;
        self.ct = ct;
        ctx
    }

    #[inline]
    fn encode_const_run(&mut self, entry: &mut u8, bit: u8, mut count: usize) {
        while count > 0 {
            let packed = *entry;
            if (packed & 1) == bit {
                let state_idx = usize::from((packed >> 1) & 0x3f);
                let qe = u32::from(PACKED_STATES[usize::from(packed & PACKED_MASK)].qe);
                let avail = self.a.wrapping_sub(0x8000);
                let max_fast = div_by_qe(avail, state_idx, qe) as usize;
                if max_fast > 0 {
                    let step = count.min(max_fast);
                    let delta = (step as u32).wrapping_mul(qe);
                    self.a = self.a.wrapping_sub(delta);
                    self.c = self.c.wrapping_add(delta);
                    count -= step;
                    if count == 0 {
                        return;
                    }
                }
            }
            self.encode_entry(entry, bit);
            count -= 1;
        }
    }

    /// Encodes `count` consecutive zero bits in context 0, collapsing runs that
    /// stay above the 0x8000 renormalization threshold into a single subtraction
    /// and producing bit-for-bit identical output to `count` calls to `encode`.
    #[inline]
    pub(crate) fn encode_zero_run_ctx0(&mut self, contexts: &mut [u8], count: usize) {
        self.encode_const_run(&mut contexts[0], 0, count);
    }

    /// Encodes `count` consecutive one bits in context `0xffff`, bit-identical
    /// to `count` calls to `encode_u16(..., 0xffff, 1)`.
    #[inline]
    pub(crate) fn encode_one_run_ctx_ffff(&mut self, contexts: &mut [u8; 65536], count: usize) {
        self.encode_const_run(&mut contexts[0xffff], 1, count);
    }

    pub(crate) fn finish(mut self) -> Vec<u8> {
        let limit = self.c + self.a;
        self.c |= 0xffff;
        if self.c >= limit {
            self.c = self.c.wrapping_sub(0x8000);
        }
        self.c <<= self.ct;
        self.byte_out();
        self.c <<= self.ct;
        self.byte_out();
        self.output.push(self.buffered_byte);
        if self.buffered_byte != 0xff {
            self.output.push(0xff);
        }
        self.output.push(0xac);
        self.output
    }

    #[cold]
    #[inline(never)]
    fn renormalize_slow(&mut self, mut shift: u8) {
        loop {
            let step = self.ct;
            self.a <<= step;
            self.c <<= step;
            shift = shift.wrapping_sub(step);
            self.byte_out();
            if shift == 0 {
                break;
            }
            if shift < self.ct {
                self.a <<= shift;
                self.c <<= shift;
                self.ct = self.ct.wrapping_sub(shift);
                break;
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn byte_out(&mut self) {
        if self.buffered_byte == 0xff {
            self.emit_buffered();
            self.buffered_byte = (self.c >> 20) as u8;
            self.c &= 0x000f_ffff;
            self.ct = 7;
            return;
        }

        if self.c >= 0x0800_0000 {
            #[cfg(test)]
            if self.buffered_byte == 0xfe {
                self.carried_fe = true;
            }
            self.buffered_byte += 1;
            if self.buffered_byte == 0xff {
                self.c &= 0x07ff_ffff;
                self.emit_buffered();
                self.buffered_byte = (self.c >> 20) as u8;
                self.c &= 0x000f_ffff;
                self.ct = 7;
                return;
            }
        }

        self.emit_buffered();
        self.buffered_byte = (self.c >> 19) as u8;
        self.c &= 0x0007_ffff;
        self.ct = 8;
    }

    fn emit_buffered(&mut self) {
        if self.has_buffered_byte {
            self.output.push(self.buffered_byte);
        }
        self.has_buffered_byte = true;
    }
}

pub(crate) struct Decoder<'a> {
    data: &'a [u8],
    byte_position: usize,
    /// Unified `(chigh << 16) | clow` code register.
    c: u32,
    /// Interval register pre-shifted left by 16 (`0x8000_0000..=0xffff_0000`).
    a: u32,
    ct: u8,
    stuffed: u32,
}

impl<'a> Decoder<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Option<Self> {
        let &first = data.first()?;
        let mut decoder = Self {
            data,
            byte_position: 0,
            c: u32::from(first) << 16,
            a: 0x8000_0000,
            ct: 0,
            stuffed: 0,
        };
        decoder.byte_in();
        decoder.c <<= 7;
        decoder.ct = decoder.ct.wrapping_sub(7);
        Some(decoder)
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn decode(&mut self, contexts: &mut [u8], context: usize) -> u8 {
        self.decode_entry(&mut contexts[context])
    }

    #[inline(always)]
    pub(crate) fn decode_u16(&mut self, contexts: &mut [u8; 65536], context: u16) -> u8 {
        self.decode_entry(&mut contexts[usize::from(context)])
    }

    #[inline(always)]
    fn decode_entry(&mut self, entry: &mut u8) -> u8 {
        let packed = *entry;
        let state = PACKED_STATES[usize::from(packed & PACKED_MASK)];
        let qe16 = u32::from(state.qe) << 16;
        let a_sub = self.a.wrapping_sub(qe16);
        if ((a_sub as i32) < 0) & (self.c >= qe16) {
            self.a = a_sub;
            self.c = self.c.wrapping_sub(qe16);
            return packed & 1;
        }
        let c_ge_qe = self.c >= qe16;
        let a_lt_qe = a_sub < qe16;
        if c_ge_qe {
            self.c = self.c.wrapping_sub(qe16);
        }
        let is_lps = c_ge_qe == a_lt_qe;
        let a = if c_ge_qe { a_sub } else { qe16 };
        let bit = (packed & 1) ^ u8::from(is_lps);
        *entry = if is_lps {
            state.nlps_packed
        } else {
            state.nmps_packed
        };
        let shift = a.leading_zeros() as u8;
        if shift <= self.ct {
            self.a = a << shift;
            self.c <<= shift;
            self.ct = self.ct.wrapping_sub(shift);
        } else {
            self.renormalize_slow(a, shift);
        }
        bit
    }

    /// Decodes 8 pixels of one byte while keeping `a`, `c`, and `ct` in registers.
    #[inline(always)]
    pub(crate) fn decode_byte(
        &mut self,
        contexts: &mut [u8; 65536],
        mut ctx: u16,
        next_c1: u8,
        next_c2: u8,
    ) -> (u8, u16) {
        let mut a = self.a;
        let mut c = self.c;
        let mut ct = self.ct;
        let mut n1 = u16::from(next_c1) << 4;
        let mut n2 = next_c2;
        let mut out_byte = 0u8;
        for _ in 0..8 {
            let entry = &mut contexts[usize::from(ctx)];
            let packed = *entry;
            let state = PACKED_STATES[usize::from(packed & PACKED_MASK)];
            let qe16 = u32::from(state.qe) << 16;
            let a_sub = a.wrapping_sub(qe16);
            let bit = if ((a_sub as i32) < 0) & (c >= qe16) {
                a = a_sub;
                c = c.wrapping_sub(qe16);
                packed & 1
            } else {
                let c_ge_qe = c >= qe16;
                let a_lt_qe = a_sub < qe16;
                if c_ge_qe {
                    c = c.wrapping_sub(qe16);
                }
                let is_lps = c_ge_qe == a_lt_qe;
                let a_next = if c_ge_qe { a_sub } else { qe16 };
                let bit = (packed & 1) ^ u8::from(is_lps);
                *entry = if is_lps {
                    state.nlps_packed
                } else {
                    state.nmps_packed
                };
                let shift = a_next.leading_zeros() as u8;
                if shift <= ct {
                    a = a_next << shift;
                    c <<= shift;
                    ct = ct.wrapping_sub(shift);
                } else {
                    self.c = c;
                    self.ct = ct;
                    self.renormalize_slow(a_next, shift);
                    a = self.a;
                    c = self.c;
                    ct = self.ct;
                }
                bit
            };
            out_byte = (out_byte << 1) | bit;
            ctx = ((ctx << 1) & 0xf7ee)
                | (n1 & 0x0800)
                | u16::from((n2 >> 3) & 0x10)
                | u16::from(bit);
            n1 <<= 1;
            n2 <<= 1;
        }
        self.a = a;
        self.c = c;
        self.ct = ct;
        (out_byte, ctx)
    }

    #[inline]
    fn decode_const_run(
        &mut self,
        entry: &mut u8,
        expected_bit: u8,
        max_bits: usize,
    ) -> (usize, bool) {
        let mut decoded = 0usize;
        while decoded < max_bits {
            let packed = *entry;
            if (packed & 1) == expected_bit {
                let state_idx = usize::from((packed >> 1) & 0x3f);
                let qe = u32::from(PACKED_STATES[usize::from(packed & PACKED_MASK)].qe);
                let avail = self.a.wrapping_sub(0x8000_0000).min(self.c) >> 16;
                let max_fast = div_by_qe(avail, state_idx, qe) as usize;
                if max_fast > 0 {
                    let step = (max_bits - decoded).min(max_fast);
                    let delta = (step as u32).wrapping_mul(qe << 16);
                    self.a = self.a.wrapping_sub(delta);
                    self.c = self.c.wrapping_sub(delta);
                    decoded += step;
                    continue;
                }
            }
            if self.decode_entry(entry) != expected_bit {
                return (decoded, true);
            }
            decoded += 1;
        }
        (decoded, false)
    }

    /// Decodes up to `max_bits` consecutive zero bits in context 0, collapsing
    /// runs that stay above both `0x8000` (in `a`) and `qe` (in `chigh`) into a
    /// single subtraction. Returns `(zero_bits, hit_one)`: when `hit_one` is
    /// `true`, `zero_bits` leading zeros followed by one `1` bit have been
    /// consumed; when `false`, all `max_bits` bits were zero.
    #[inline]
    pub(crate) fn decode_zero_run_ctx0(
        &mut self,
        contexts: &mut [u8],
        max_bits: usize,
    ) -> (usize, bool) {
        self.decode_const_run(&mut contexts[0], 0, max_bits)
    }

    /// Decodes up to `max_bits` consecutive one bits in context `0xffff`.
    /// Returns `(one_bits, hit_zero)`.
    #[inline]
    pub(crate) fn decode_one_run_ctx_ffff(
        &mut self,
        contexts: &mut [u8; 65536],
        max_bits: usize,
    ) -> (usize, bool) {
        self.decode_const_run(&mut contexts[0xffff], 1, max_bits)
    }

    pub(crate) fn stuffed(&self) -> u32 {
        self.stuffed
    }

    #[cold]
    #[inline(never)]
    fn renormalize_slow(&mut self, mut a: u32, mut rem: u8) {
        if self.ct > 0 {
            let step = self.ct;
            a <<= step;
            self.c <<= step;
            rem = rem.wrapping_sub(step);
            self.ct = 0;
        }
        loop {
            self.byte_in();
            let step = rem.min(self.ct);
            a <<= step;
            self.c <<= step;
            self.ct = self.ct.wrapping_sub(step);
            rem = rem.wrapping_sub(step);
            if rem == 0 {
                break;
            }
        }
        self.a = a;
    }

    #[cold]
    #[inline(never)]
    fn byte_in(&mut self) {
        let current = self.data[self.byte_position];
        if current == 0xff {
            let next = self
                .data
                .get(self.byte_position + 1)
                .copied()
                .unwrap_or(0xff);
            if next > 0x8f {
                self.stuffed = self.stuffed.wrapping_add(1);
                self.c = self.c.wrapping_add(0xff00);
                self.ct = 8;
            } else {
                self.byte_position += 1;
                self.c = self.c.wrapping_add(u32::from(next) << 9);
                self.ct = 7;
            }
        } else {
            self.byte_position += 1;
            match self.data.get(self.byte_position) {
                Some(&next) => self.c = self.c.wrapping_add(u32::from(next) << 8),
                None => {
                    self.stuffed = self.stuffed.wrapping_add(1);
                    self.c = self.c.wrapping_add(0xff00);
                }
            }
            self.ct = 8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUBLISHED_INPUT: [u8; 32] = [
        0x00, 0x02, 0x00, 0x51, 0x00, 0x00, 0x00, 0xc0, 0x03, 0x52, 0x87, 0x2a, 0xaa, 0xaa, 0xaa,
        0xaa, 0x82, 0xc0, 0x20, 0x00, 0xfc, 0xd7, 0x9e, 0xf6, 0xbf, 0x7f, 0xed, 0x90, 0x4f, 0x46,
        0xa3, 0xbf,
    ];
    const PUBLISHED_STREAM: [u8; 30] = [
        0x84, 0xc7, 0x3b, 0xfc, 0xe1, 0xa1, 0x43, 0x04, 0x02, 0x20, 0x00, 0x00, 0x41, 0x0d, 0xbb,
        0x86, 0xf4, 0x31, 0x7f, 0xff, 0x88, 0xff, 0x37, 0x47, 0x1a, 0xdb, 0x6a, 0xdf, 0xff, 0xac,
    ];

    #[test]
    fn reciprocal_division_is_exact_for_all_states_and_intervals() {
        for (idx, &(qe, _, _, _)) in BASE_STATES.iter().enumerate() {
            let qe_u32 = u32::from(qe);
            for n in 0..=0x7fffu32 {
                assert_eq!(
                    div_by_qe(n, idx, qe_u32),
                    n / qe_u32,
                    "state={idx} qe={qe} n={n}"
                );
            }
        }
    }

    #[test]
    fn matches_t88_annex_h_mq_vector() {
        let mut encoder = Encoder::new();
        let mut context = [0];
        for byte in PUBLISHED_INPUT {
            for shift in (0..8).rev() {
                encoder.encode(&mut context, 0, byte >> shift & 1);
            }
        }
        assert_eq!(encoder.finish(), PUBLISHED_STREAM);
    }

    #[test]
    fn decodes_t88_annex_h_mq_vector() {
        let mut decoder = Decoder::new(&PUBLISHED_STREAM).unwrap();
        let mut context = [0];
        let mut decoded = [0; 32];
        for (index, byte) in decoded.iter_mut().enumerate() {
            for shift in (0..8).rev() {
                *byte |= decoder.decode(&mut context, 0) << shift;
            }
            assert_eq!(*byte, PUBLISHED_INPUT[index]);
        }
    }

    #[test]
    fn matches_short_message_mq_vectors() {
        assert_eq!(Encoder::new().finish(), [0xff, 0x7f, 0xff, 0xac]);

        for (bit, expected) in [
            (0, &[0x7f, 0xff, 0xac][..]),
            (1, &[0xff, 0x7f, 0xff, 0xac][..]),
        ] {
            let mut encoder = Encoder::new();
            let mut context = [0];
            encoder.encode(&mut context, 0, bit);
            assert_eq!(encoder.finish(), expected);
        }
    }

    #[test]
    fn carries_a_buffered_fe_to_ff() {
        // Each token stores a known MQ context state in bits 0..=6 and the
        // input bit in bit 7. This short sequence reaches Annex E.9's carry
        // branch with B=0xFE.
        const SEQUENCE: [u8; 22] = [
            12, 19, 92, 167, 167, 195, 189, 51, 219, 29, 204, 164, 60, 135, 169, 2, 1, 129, 25,
            171, 12, 214,
        ];
        let mut encoder = Encoder::new();
        let mut context = [0];
        for token in SEQUENCE {
            context[0] = token & 0x7f;
            encoder.encode(&mut context, 0, token >> 7);
        }
        assert!(encoder.carried_fe);
        assert_eq!(encoder.finish(), [0x29, 0xff, 0x05, 0x3f, 0x13, 0xff, 0xac]);
    }

    #[test]
    fn decode_zero_run_ctx0_matches_bit_by_bit_decode() {
        for run_len in [0usize, 1, 7, 8, 9, 31, 64, 513, 4096] {
            for trailing_one in [false, true] {
                let mut encoder = Encoder::new();
                let mut enc_ctx = [0u8; 4];
                encoder.encode_zero_run_ctx0(&mut enc_ctx, run_len);
                if trailing_one {
                    encoder.encode(&mut enc_ctx, 0, 1);
                }
                let stream = encoder.finish();

                let mut fast_dec = Decoder::new(&stream).unwrap();
                let mut ref_dec = Decoder::new(&stream).unwrap();
                let mut fast_ctx = [0u8; 4];
                let mut ref_ctx = [0u8; 4];

                let query_len = run_len + usize::from(trailing_one);
                let (zero_bits, hit_one) = fast_dec.decode_zero_run_ctx0(&mut fast_ctx, query_len);

                let mut ref_zeros = 0usize;
                let mut ref_hit_one = false;
                for _ in 0..query_len {
                    if ref_dec.decode(&mut ref_ctx, 0) != 0 {
                        ref_hit_one = true;
                        break;
                    }
                    ref_zeros += 1;
                }

                assert_eq!((zero_bits, hit_one), (ref_zeros, ref_hit_one));
                assert_eq!((zero_bits, hit_one), (run_len, trailing_one));
                assert_eq!(fast_ctx, ref_ctx);
                assert_eq!(fast_dec.stuffed(), ref_dec.stuffed());
            }
        }
    }

    #[test]
    fn decode_one_run_ctx_ffff_matches_bit_by_bit_decode() {
        for run_len in [0usize, 1, 7, 8, 9, 31, 64, 513, 4096] {
            for trailing_zero in [false, true] {
                let mut encoder = Encoder::new();
                let mut enc_ctx = Box::new([0u8; 65536]);
                encoder.encode_one_run_ctx_ffff(&mut enc_ctx, run_len);
                if trailing_zero {
                    encoder.encode_u16(&mut enc_ctx, 0xffff, 0);
                }
                let stream = encoder.finish();

                let mut fast_dec = Decoder::new(&stream).unwrap();
                let mut ref_dec = Decoder::new(&stream).unwrap();
                let mut fast_ctx = Box::new([0u8; 65536]);
                let mut ref_ctx = Box::new([0u8; 65536]);

                let query_len = run_len + usize::from(trailing_zero);
                let (one_bits, hit_zero) =
                    fast_dec.decode_one_run_ctx_ffff(&mut fast_ctx, query_len);

                let mut ref_ones = 0usize;
                let mut ref_hit_zero = false;
                for _ in 0..query_len {
                    if ref_dec.decode_u16(&mut ref_ctx, 0xffff) == 0 {
                        ref_hit_zero = true;
                        break;
                    }
                    ref_ones += 1;
                }

                assert_eq!((one_bits, hit_zero), (ref_ones, ref_hit_zero));
                assert_eq!((one_bits, hit_zero), (run_len, trailing_zero));
                assert_eq!(fast_ctx[0xffff], ref_ctx[0xffff]);
                assert_eq!(fast_dec.stuffed(), ref_dec.stuffed());
            }
        }
    }
}
