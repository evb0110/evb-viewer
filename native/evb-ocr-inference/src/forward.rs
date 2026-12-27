// Modified by EVB Viewer: removed upstream diagnostics.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/lstm/lstm.cpp, src/lstm/fullyconnected.cpp,
// src/lstm/convolve.cpp, src/lstm/series.cpp, src/lstm/networkio.cpp,
// src/lstm/weightmatrix.cpp and related files listed in NOTICE
//   (C) Copyright 2013, Google Inc.
//   (C) Copyright 2014, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Forward pass. A flat `[h][w][c]` tensor instead of NetworkIO/StrideMap (batch=1; t = y*w + x,
//! identical to Tesseract's t ordering).
use crate::act::{self, TRand};
use crate::gemm::{self, PackedF32, PackedI8};
use crate::model::{Layer, NT, Weights};

#[derive(Clone)]
pub enum Data {
    I(Vec<i8>),
    F(Vec<f32>),
}
#[derive(Clone)]
pub struct Tensor {
    pub h: usize,
    pub w: usize,
    pub c: usize,
    pub d: Data,
}
impl Tensor {
    pub fn is_int(&self) -> bool {
        matches!(self.d, Data::I(_))
    }
    fn new_like(int: bool, h: usize, w: usize, c: usize) -> Tensor {
        let n = h * w * c;
        Tensor {
            h,
            w,
            c,
            d: if int {
                Data::I(vec![0; n])
            } else {
                Data::F(vec![0.0; n])
            },
        }
    }
    pub fn f(&self) -> &[f32] {
        match &self.d {
            Data::F(v) => v,
            _ => panic!("float expected"),
        }
    }
    pub fn i(&self) -> &[i8] {
        match &self.d {
            Data::I(v) => v,
            _ => panic!("int expected"),
        }
    }
}

/// Pre-packaged layer, independent of training.
pub enum Prep {
    Input,
    Series(Vec<Prep>),
    Parallel(Vec<Prep>),
    Reversed(NT, Box<Prep>),
    Convolve {
        ni: usize,
        hx: usize,
        hy: usize,
    },
    Maxpool {
        sx: usize,
        sy: usize,
    },
    Reconfig {
        sx: usize,
        sy: usize,
    },
    FC {
        kind: NT,
        ni: usize,
        no: usize,
        lin: Lin,
    },
    /// Bit-exact fusion of `Convolve(ni=1, 3x3) -> FC(Tanh, 9->no, float) -> Maxpool(sx, sy)`.
    /// Uses `max(tanh(z)) == tanh(max(z))` and preserves exact border RNG order.
    Conv3x3TanhMaxpool {
        no: usize,
        sx: usize,
        sy: usize,
        lin: Lin,
    },
    /// 1D LSTM fast path (rows independent, batched)
    Lstm {
        summary: bool,
        ni: usize,
        ns: usize,
        wx: Lin,
        wh: Lin,
    },
    /// 2D and/or inner-softmax LSTM: time steps processed one by one in StrideMap order
    LstmGen(Box<LstmGen>),
}

/// General form of lstm.cpp LSTM::Forward (2D, LSTMSoftmax, LSTMBinarySoftmax).
pub struct LstmGen {
    pub summary: bool,
    pub is_2d: bool,
    pub ns: usize,
    /// softmax feedback width (0, no or ceil_log2(no))
    pub nf: usize,
    /// softmax output count (0 if there is no softmax)
    pub no: usize,
    /// NT_LSTM_SOFTMAX_ENCODED: binary code of the feedback argmax
    pub encoded: bool,
    /// input columns [0, ni) + bias; rows CI, GI, GF1, GO(, GFS)
    pub wx: Lin,
    /// recurrent columns [ni, na): [softmax (nf) | output (ns) | 2D output (ns)]
    pub wr: Lin,
    /// inner FullyConnected (type, weight)
    pub softmax: Option<(NT, Lin)>,
}

/// Linear layer: int8 (bias*127 pre-scaled to i32, per-row scales) or f32 (bias separate).
pub enum Lin {
    I {
        a: PackedI8,
        bias: Vec<i32>,
        scale: Vec<f32>,
    },
    F {
        a: PackedF32,
        bias: Vec<f32>,
    },
}

impl Lin {
    /// Packs columns [c0, c0+k) of the weight matrices (gates joined one below the other)
    /// directly into packed panels without concatenating them into a temporary buffer.
    fn from(ws: &[Weights], c0: usize, k: usize, with_bias: bool) -> Lin {
        match &ws[0] {
            Weights::Int { .. } => {
                let cols = ws[0].cols();
                let m: usize = ws
                    .iter()
                    .filter_map(|w| match w {
                        Weights::Int { rows, .. } => Some(*rows),
                        Weights::Float { .. } => None,
                    })
                    .sum();
                let mut stack = [(&[][..], 0usize); 8];
                let mut heap = Vec::new();
                let mut count = 0usize;
                let mut bias = Vec::with_capacity(m);
                let mut scale = Vec::with_capacity(m);
                for w in ws {
                    if let Weights::Int {
                        rows,
                        cols: c,
                        w,
                        scales,
                    } = w
                    {
                        if ws.len() <= stack.len() {
                            stack[count] = (w.as_slice(), *rows);
                            count += 1;
                        } else {
                            heap.push((w.as_slice(), *rows));
                        }
                        for r in 0..*rows {
                            bias.push(if with_bias {
                                w[r * c + c - 1] as i32 * 127
                            } else {
                                0
                            });
                        }
                        scale.extend_from_slice(&scales[..*rows]);
                    }
                }
                let blocks = if ws.len() <= stack.len() {
                    &stack[..count]
                } else {
                    &heap
                };
                Lin::I {
                    a: PackedI8::from_blocks(blocks, cols, c0, k),
                    bias,
                    scale,
                }
            }
            Weights::Float { .. } => {
                let cols = ws[0].cols();
                let m: usize = ws
                    .iter()
                    .filter_map(|w| match w {
                        Weights::Float { rows, .. } => Some(*rows),
                        Weights::Int { .. } => None,
                    })
                    .sum();
                let mp = m.next_multiple_of(8);
                let mut stack = [(&[][..], 0usize); 8];
                let mut heap = Vec::new();
                let mut count = 0usize;
                let mut bias = Vec::with_capacity(mp);
                for w in ws {
                    if let Weights::Float { rows, cols: c, w } = w {
                        if ws.len() <= stack.len() {
                            stack[count] = (w.as_slice(), *rows);
                            count += 1;
                        } else {
                            heap.push((w.as_slice(), *rows));
                        }
                        for r in 0..*rows {
                            bias.push(if with_bias { w[r * c + c - 1] } else { 0.0 });
                        }
                    }
                }
                let blocks = if ws.len() <= stack.len() {
                    &stack[..count]
                } else {
                    &heap
                };
                let a = PackedF32::from_blocks(blocks, cols, c0, k);
                bias.resize(a.mp, 0.0);
                Lin::F { a, bias }
            }
        }
    }
    fn m(&self) -> usize {
        match self {
            Lin::I { a, .. } => a.m,
            Lin::F { a, .. } => a.m,
        }
    }
    /// number of (rows, columns used)
    fn m_k(&self) -> (usize, usize) {
        match self {
            Lin::I { a, .. } => (a.m, a.k),
            Lin::F { a, .. } => (a.m, a.k),
        }
    }
}

/// Packs the network. `Err` on inconsistent weight dimensions; with networks verified by
/// `Model::load` it does not fail.
pub fn try_prepare(l: &Layer) -> Result<Prep, String> {
    Ok(match l {
        Layer::Input { .. } => Prep::Input,
        Layer::Series(v) => {
            let mut flat = Vec::new();
            for item in v {
                match try_prepare(item)? {
                    Prep::Series(inner) => flat.extend(inner),
                    other => flat.push(other),
                }
            }
            let mut fused = Vec::with_capacity(flat.len());
            let mut q = std::collections::VecDeque::from(flat);
            while let Some(first) = q.pop_front() {
                let can_fuse = matches!(
                    (&first, q.front(), q.get(1)),
                    (
                        Prep::Convolve {
                            ni: 1,
                            hx: 1,
                            hy: 1
                        },
                        Some(Prep::FC {
                            kind: NT::Tanh,
                            ni: 9,
                            lin: Lin::F { .. },
                            ..
                        }),
                        Some(Prep::Maxpool { .. }),
                    )
                );
                if can_fuse {
                    let Some(Prep::FC { no, lin, .. }) = q.pop_front() else {
                        unreachable!()
                    };
                    let Some(Prep::Maxpool { sx, sy }) = q.pop_front() else {
                        unreachable!()
                    };
                    fused.push(Prep::Conv3x3TanhMaxpool { no, sx, sy, lin });
                } else {
                    fused.push(first);
                }
            }
            Prep::Series(fused)
        }
        Layer::Parallel { subs, .. } => {
            Prep::Parallel(subs.iter().map(try_prepare).collect::<Result<_, _>>()?)
        }
        Layer::Reversed { kind, sub } => Prep::Reversed(*kind, Box::new(try_prepare(sub)?)),
        Layer::Convolve { ni, hx, hy } => Prep::Convolve {
            ni: *ni,
            hx: *hx,
            hy: *hy,
        },
        Layer::Maxpool { sx, sy, .. } => Prep::Maxpool { sx: *sx, sy: *sy },
        Layer::Reconfig { sx, sy, .. } => Prep::Reconfig { sx: *sx, sy: *sy },
        Layer::FC { kind, ni, no, w } => {
            let ws = std::slice::from_ref(w);
            check_weights(ws, *no, ni + 1)?;
            Prep::FC {
                kind: *kind,
                ni: *ni,
                no: *no,
                lin: Lin::from(ws, 0, *ni, true),
            }
        }
        Layer::Lstm {
            kind,
            ni,
            ns,
            no,
            nf,
            is_2d,
            gates,
            softmax,
        } => {
            let na = ni + nf + ns + if *is_2d { *ns } else { 0 };
            if gates.len() != if *is_2d { 5 } else { 4 } {
                return Err("invalid LSTM gate count".into());
            }
            check_weights(gates, *ns, na + 1)?;
            if softmax.is_none() && !*is_2d {
                return Ok(Prep::Lstm {
                    summary: *kind == NT::LstmSummary,
                    ni: *ni,
                    ns: *ns,
                    wx: Lin::from(gates, 0, *ni, true),
                    wh: Lin::from(gates, *ni, *ns, false),
                });
            }
            let sm = match softmax.as_deref() {
                None => None,
                Some(Layer::FC {
                    kind: sk,
                    ni: sni,
                    no: sno,
                    w,
                }) if sni == ns && sno == no => {
                    let ws = std::slice::from_ref(w);
                    check_weights(ws, *no, ns + 1)?;
                    Some((*sk, Lin::from(ws, 0, *ns, true)))
                }
                Some(_) => {
                    return Err(
                        "LSTM softmax sub-layer is not an FC or its size is incompatible".into(),
                    );
                }
            };
            if (sm.is_some() && *nf > *no) || (sm.is_none() && *nf != 0) {
                return Err("LSTM nf inconsistent".into());
            }
            Prep::LstmGen(Box::new(LstmGen {
                summary: *kind == NT::LstmSummary,
                is_2d: *is_2d,
                ns: *ns,
                nf: *nf,
                no: if sm.is_some() { *no } else { 0 },
                encoded: *kind == NT::LstmSoftmaxEncoded,
                wx: if float_w(gates) {
                    Lin::from(gates, 0, na, true)
                } else {
                    Lin::from(gates, 0, *ni, true)
                },
                wr: Lin::from(gates, *ni, na - ni, false),
                softmax: sm,
            }))
        }
    })
}

fn float_w(g: &[Weights]) -> bool {
    matches!(g[0], Weights::Float { .. })
}

/// Panicking version of `try_prepare` (old signature). It may panic on unverified, hand-built
/// networks; library users should use `try_prepare`.
pub fn prepare(l: &Layer) -> Prep {
    try_prepare(l).unwrap_or_else(|e| panic!("invalid network: {e}"))
}

/// Verifies that the weight matrices are in the same mode, `rows` x `cols` and (if int) sufficiently scaled.
fn check_weights(ws: &[Weights], rows: usize, cols: usize) -> Result<(), String> {
    let int = ws[0].is_int();
    for w in ws {
        let ok = match w {
            Weights::Int {
                rows: r,
                cols: c,
                w,
                scales,
            } => w.len() == r * c && scales.len() >= *r,
            Weights::Float {
                rows: r,
                cols: c,
                w,
            } => w.len() == r * c,
        };
        if !ok || w.rows() != rows || w.cols() != cols || w.is_int() != int {
            return Err(format!(
                "weight matrix {}x{} (expected {rows}x{cols})",
                w.rows(),
                w.cols()
            ));
        }
    }
    Ok(())
}

pub struct Ctx {
    pub rng: TRand,
    // reused buffers
    xf: Vec<f32>,
    acc: Vec<i32>,
    accf: Vec<f32>,
}
impl Ctx {
    /// Resets the same Ctx for a new line (buffers are kept).
    pub fn reset(&mut self, sample_iteration: i32) {
        let seed = (sample_iteration as i64).wrapping_mul(0x10000001) as u64;
        self.rng = TRand::new(seed);
        self.rng.int_rand();
    }
    /// Takes over `donor`'s scratch buffers where they are larger than this context's own (whose buffers are
    /// then released). The buffers are pure scratch (always resized and overwritten before use).
    pub fn take_scratch(&mut self, donor: &mut Ctx) {
        if donor.xf.capacity() > self.xf.capacity() {
            self.xf = std::mem::take(&mut donor.xf);
        }
        if donor.acc.capacity() > self.acc.capacity() {
            self.acc = std::mem::take(&mut donor.acc);
        }
        if donor.accf.capacity() > self.accf.capacity() {
            self.accf = std::mem::take(&mut donor.accf);
        }
    }
    /// Same RNG as LSTMRecognizer::SetRandomSeed() + the state before PreparePixInput.
    pub fn new(sample_iteration: i32) -> Ctx {
        let seed = (sample_iteration as i64).wrapping_mul(0x10000001) as u64;
        let mut rng = TRand::new(seed);
        rng.int_rand();
        Ctx {
            rng,
            xf: vec![],
            acc: vec![],
            accf: vec![],
        }
    }
}

/// Applies Lin to N input vectors (input rows are `c` long). The result is raw (unactivated) float.
/// On the int path: ((acc + bias*127) as f32) * scale — bit-exact with Tesseract ExtractResults.
fn apply_lin(lin: &Lin, input: &Tensor, n: usize, ctx: &mut Ctx, out: &mut Vec<f32>) {
    let c = input.c;
    let m = lin.m();
    out.resize(n * m, 0.0);
    match lin {
        Lin::I { a, bias, scale } => {
            gemm::gemm_i8_into(a, input.i(), c, n, &mut ctx.acc);
            for j in 0..n {
                for r in 0..m {
                    out[j * m + r] = (ctx.acc[j * a.mp + r] + bias[r]) as f32 * scale[r];
                }
            }
        }
        Lin::F { a, bias } => {
            let src = input.f();
            if m == a.mp {
                gemm::gemm_f32_strided(a, Some(bias), src, c, n, out, a.mp, false);
            } else {
                const CHUNK: usize = 96;
                let mut j0 = 0;
                while j0 < n {
                    let nb = CHUNK.min(n - j0);
                    ctx.xf.resize(nb * a.mp, 0.0);
                    gemm::gemm_f32_strided(
                        a,
                        Some(bias),
                        &src[j0 * c..],
                        c,
                        nb,
                        &mut ctx.xf,
                        a.mp,
                        false,
                    );
                    for j in 0..nb {
                        out[(j0 + j) * m..(j0 + j + 1) * m]
                            .copy_from_slice(&ctx.xf[j * a.mp..j * a.mp + m]);
                    }
                    j0 += nb;
                }
            }
        }
    }
}

pub fn forward(p: &Prep, x: Tensor, ctx: &mut Ctx) -> Tensor {
    match p {
        Prep::Input => x,
        Prep::Series(v) => v.iter().fold(x, |acc, l| forward(l, acc, ctx)),
        Prep::Parallel(subs) => {
            // Parallel::Forward: all sub-networks sequentially with the same input (RNG order preserved);
            // the output shape is the first sub-network's, concatenated along the channel axis with NetworkIO::CopyPacking.
            let outs: Vec<Tensor> = subs.iter().map(|s| forward(s, x.clone(), ctx)).collect();
            concat_parallel(&outs.iter().collect::<Vec<_>>())
        }
        Prep::Reversed(kind, sub) => {
            if let (
                NT::XYTranspose | NT::XReversed,
                Prep::Lstm {
                    summary,
                    ns,
                    wx: Lin::F { a, bias },
                    wh: Lin::F { a: ah, .. },
                    ..
                },
            ) = (*kind, sub.as_ref())
            {
                let dir = if *kind == NT::XYTranspose {
                    LstmDir::XYTranspose
                } else {
                    LstmDir::XReversed
                };
                return lstm_multi_f32_dir(&[&x], dir, *summary, *ns, a, ah, bias)
                    .pop()
                    .expect("single output");
            }
            let r = reverse(*kind, &x);
            let y = forward(sub, r, ctx);
            reverse(*kind, &y)
        }
        Prep::Convolve { ni, hx, hy } => convolve(&x, *ni, *hx, *hy, ctx),
        Prep::Maxpool { sx, sy } => maxpool(&x, *sx, *sy),
        Prep::Conv3x3TanhMaxpool { no, sx, sy, lin } => {
            conv3x3_tanh_maxpool(&x, *no, *sx, *sy, lin, ctx)
        }
        Prep::FC {
            kind,
            no,
            lin: Lin::I { a, bias, scale },
            ..
        } if x.is_int() && *kind != NT::Softmax => fc_int(&x, *kind, *no, a, bias, scale, ctx),
        Prep::FC { kind, no, lin, .. } => {
            let n = x.h * x.w;
            let out_int = x.is_int() && *kind != NT::Softmax;
            let d = if out_int {
                let mut raw = std::mem::take(&mut ctx.accf);
                apply_lin(lin, &x, n, ctx, &mut raw);
                let raw_s = &mut raw[..n * no];
                fc_activate(*kind, raw_s, *no);
                let mut q = vec![0i8; n * no];
                act::quantize_slice(raw_s, &mut q);
                ctx.accf = raw;
                Data::I(q)
            } else {
                let mut out = Vec::new();
                apply_lin(lin, &x, n, ctx, &mut out);
                fc_activate(*kind, &mut out[..n * no], *no);
                Data::F(out)
            };
            Tensor {
                h: x.h,
                w: x.w,
                c: *no,
                d,
            }
        }
        Prep::Lstm {
            summary,
            ns,
            wx,
            wh,
            ..
        } => lstm(&x, *summary, *ns, wx, wh),
        Prep::Reconfig { sx, sy } => reconfig(&x, *sx, *sy),
        Prep::LstmGen(g) => lstm_general(&x, g, ctx),
    }
}

/// Concatenation of Parallel outputs: the shape is the first sub-network's, along the channel axis with NetworkIO::CopyPacking.
fn concat_parallel(outs: &[&Tensor]) -> Tensor {
    let (h, w) = (outs[0].h, outs[0].w);
    let c: usize = outs.iter().map(|o| o.c).sum();
    let mut o = Tensor::new_like(outs[0].is_int(), h, w, c);
    let mut off = 0;
    for s in outs {
        // CopyPacking: copy as many time steps as the source has (the rest stay zero)
        let n = (s.h * s.w).min(h * w);
        for t in 0..n {
            copy_ch(&mut o.d, t * c + off, &s.d, t * s.c, s.c);
        }
        off += s.c;
    }
    o
}

/// Runs several independent inputs (e.g. the lines of a page) forward together; `ctxs[i]` is the context
/// of input `i` (its RNG must be in the state after input preparation, same as [`forward`]).
///
/// 1D LSTM layers run for all inputs together (`lstm_multi`): the per-step recurrent
/// product becomes a GEMM instead of a GEMV (weights are read once per step). The other layers run per input
/// sequentially. The result of each input (and the RNG consumption order) is bit-exact with running
/// [`forward`] alone.
pub fn forward_batch(p: &Prep, xs: Vec<Tensor>, ctxs: &mut [Ctx]) -> Vec<Tensor> {
    assert_eq!(xs.len(), ctxs.len(), "input and context counts differ");
    if xs.len() <= 1 {
        return xs
            .into_iter()
            .zip(ctxs.iter_mut())
            .map(|(x, c)| forward(p, x, c))
            .collect();
    }
    match p {
        Prep::Input => xs,
        Prep::Series(v) => v.iter().fold(xs, |acc, l| forward_batch(l, acc, ctxs)),
        Prep::Parallel(subs) => {
            // sub-networks sequentially (per input the RNG order is the same as Parallel::Forward: sub-network 0, 1, ...)
            let outs: Vec<Vec<Tensor>> = subs
                .iter()
                .map(|s| forward_batch(s, xs.clone(), ctxs))
                .collect();
            (0..xs.len())
                .map(|i| concat_parallel(&outs.iter().map(|o| &o[i]).collect::<Vec<_>>()))
                .collect()
        }
        Prep::Reversed(kind, sub) => {
            if let (
                NT::XYTranspose | NT::XReversed,
                Prep::Lstm {
                    summary,
                    ns,
                    wx: Lin::F { a, bias },
                    wh: Lin::F { a: ah, .. },
                    ..
                },
            ) = (*kind, sub.as_ref())
            {
                let dir = if *kind == NT::XYTranspose {
                    LstmDir::XYTranspose
                } else {
                    LstmDir::XReversed
                };
                let refs: Vec<&Tensor> = xs.iter().collect();
                return lstm_multi_f32_dir(&refs, dir, *summary, *ns, a, ah, bias);
            }
            let r: Vec<Tensor> = xs.iter().map(|x| reverse(*kind, x)).collect();
            forward_batch(sub, r, ctxs)
                .iter()
                .map(|y| reverse(*kind, y))
                .collect()
        }
        Prep::FC {
            kind,
            no,
            lin: Lin::F { a, bias },
            ..
        } if xs.iter().all(|x| !x.is_int()) => fc_batch_f32(&xs, *kind, *no, a, bias),
        Prep::Lstm {
            summary,
            ns,
            wx,
            wh,
            ..
        } => lstm_multi(&xs.iter().collect::<Vec<_>>(), *summary, *ns, wx, wh),
        _ => {
            // the inputs run one after another: their scratch buffers are handed from context to context, so a
            // batch keeps one set of (the largest) buffers instead of one per input
            let mut out = Vec::with_capacity(xs.len());
            for (i, x) in xs.into_iter().enumerate() {
                if i > 0 {
                    let (done, rest) = ctxs.split_at_mut(i);
                    rest[0].take_scratch(&mut done[i - 1]);
                }
                out.push(forward(p, x, &mut ctxs[i]));
            }
            out
        }
    }
}

/// Batched float FC across multiple input tensors: pools timesteps from all lines into
/// fixed-size chunks (multiple of 12/8/6/4 for full NEON and AVX2 GEMM tiles), streams
/// weight matrix `a` once per chunk, and applies `fc_activate` while each chunk is hot in cache.
/// Bit-exact with calling [`forward`] on each tensor individually.
fn fc_batch_f32(xs: &[Tensor], kind: NT, no: usize, a: &PackedF32, bias: &[f32]) -> Vec<Tensor> {
    const CHUNK: usize = 96;
    let mut outs: Vec<Vec<f32>> = xs.iter().map(|x| vec![0.0f32; x.h * x.w * no]).collect();
    let mut ptrs: Vec<*const f32> = Vec::with_capacity(CHUNK);
    let mut locs: Vec<(usize, usize)> = Vec::with_capacity(CHUNK);
    let mut scratch: Vec<f32> = Vec::new();
    let flush = |ptrs: &mut Vec<*const f32>,
                 locs: &mut Vec<(usize, usize)>,
                 scratch: &mut Vec<f32>,
                 outs: &mut [Vec<f32>]| {
        let nb = ptrs.len();
        if nb == 0 {
            return;
        }
        scratch.resize(nb * a.mp, 0.0);
        // SAFETY: every pointer in `ptrs` points to `a.k` contiguous `f32` values from `xs`.
        unsafe {
            gemm::gemm_f32_rows(a, Some(bias), ptrs, scratch, a.mp, false);
        }
        for (k, &(ti, step)) in locs.iter().enumerate() {
            let dst = &mut outs[ti][step * no..(step + 1) * no];
            dst.copy_from_slice(&scratch[k * a.mp..k * a.mp + no]);
            fc_activate(kind, dst, no);
        }
        ptrs.clear();
        locs.clear();
    };
    for (ti, x) in xs.iter().enumerate() {
        let n = x.h * x.w;
        let c = x.c;
        assert!(c >= a.k, "fc_batch_f32 input channel count {} < {}", c, a.k);
        let src = x.f();
        for step in 0..n {
            let row = &src[step * c..step * c + a.k];
            ptrs.push(row.as_ptr());
            locs.push((ti, step));
            if ptrs.len() == CHUNK {
                flush(&mut ptrs, &mut locs, &mut scratch, &mut outs);
            }
        }
    }
    flush(&mut ptrs, &mut locs, &mut scratch, &mut outs);
    xs.iter()
        .zip(outs)
        .map(|(x, data)| Tensor {
            h: x.h,
            w: x.w,
            c: no,
            d: Data::F(data),
        })
        .collect()
}

/// int8 input -> int8 output FC (non-Softmax): GEMM, scaling, activation and quantization
/// are fused in time-step blocks that fit in L1 (no intermediate f32 tensor). Since the element-wise
/// operations are the same, the result is independent of the block size and bit-exact with the general path.
fn fc_int(
    x: &Tensor,
    kind: NT,
    no: usize,
    a: &PackedI8,
    bias: &[i32],
    scale: &[f32],
    ctx: &mut Ctx,
) -> Tensor {
    let n = x.h * x.w;
    let c = x.c;
    let xi = x.i();
    let mut q = vec![0i8; n * no];
    let blk = (4096 / no.max(1)).clamp(1, 256);
    let mut raw = std::mem::take(&mut ctx.accf);
    let mut acc = std::mem::take(&mut ctx.acc);
    let (bias, scale) = (&bias[..no], &scale[..no]);
    let mut j0 = 0;
    while j0 < n {
        let nb = blk.min(n - j0);
        gemm::gemm_i8_into(a, &xi[j0 * c..], c, nb, &mut acc);
        raw.clear();
        raw.resize(nb * no, 0.0);
        for (rr, ar) in raw.chunks_exact_mut(no).zip(acc.chunks_exact(a.mp)) {
            for (((o, &s), &b), &v) in rr.iter_mut().zip(scale).zip(bias).zip(&ar[..no]) {
                *o = (v + b) as f32 * s;
            }
        }
        fc_activate(kind, &mut raw, no);
        act::quantize_slice(&raw, &mut q[j0 * no..(j0 + nb) * no]);
        j0 += nb;
    }
    ctx.accf = raw;
    ctx.acc = acc;
    Tensor {
        h: x.h,
        w: x.w,
        c: no,
        d: Data::I(q),
    }
}

/// FullyConnected::ForwardTimeStep activation (over `no`-length rows).
fn fc_activate(kind: NT, v: &mut [f32], no: usize) {
    match kind {
        NT::Tanh => act::tanh_slice(v),
        NT::Logistic => act::logistic_slice(v),
        NT::Relu => v
            .iter_mut()
            .for_each(|x| *x = if *x <= 0.0 { 0.0 } else { *x }),
        NT::PosClip => v.iter_mut().for_each(|x| *x = x.clamp(0.0, 1.0)),
        NT::SymClip => v.iter_mut().for_each(|x| *x = x.clamp(-1.0, 1.0)),
        NT::Softmax | NT::SoftmaxNoCtc => v.chunks_mut(no.max(1)).for_each(act::softmax_inplace),
        // NT_LINEAR (Model verification leaves no other type)
        _ => {}
    }
}

/// Copies `n` channels between two Data of the same mode (the mode difference is ruled out by verification).
fn copy_ch(dst: &mut Data, doff: usize, src: &Data, soff: usize, n: usize) {
    match (dst, src) {
        (Data::I(a), Data::I(b)) => a[doff..doff + n].copy_from_slice(&b[soff..soff + n]),
        (Data::F(a), Data::F(b)) => a[doff..doff + n].copy_from_slice(&b[soff..soff + n]),
        (Data::I(a), Data::F(b)) => act::quantize_slice(&b[soff..soff + n], &mut a[doff..doff + n]),
        (Data::F(a), Data::I(b)) => a[doff..doff + n]
            .iter_mut()
            .zip(&b[soff..soff + n])
            .for_each(|(d, &s)| *d = s as f32 / 127.0),
    }
}

/// Reconfig::Forward: stacks sx x sy blocks onto the channel axis. Output channel
/// (x * sy + y) * ni + k; dimensions are rounded down like StrideMap::ScaleXY.
fn reconfig(x: &Tensor, sx: usize, sy: usize) -> Tensor {
    let (oh, ow, ni) = (x.h / sy, x.w / sx, x.c);
    let no = ni * sx * sy;
    let mut o = Tensor::new_like(x.is_int(), oh, ow, no);
    for oy in 0..oh {
        for ox in 0..ow {
            let d0 = (oy * ow + ox) * no;
            for dx in 0..sx {
                for dy in 0..sy {
                    let s = ((oy * sy + dy) * x.w + ox * sx + dx) * ni;
                    copy_ch(&mut o.d, d0 + (dx * sy + dy) * ni, &x.d, s, ni);
                }
            }
        }
    }
    o
}

/// LSTM::Forward (lstm.cpp) general path: 2D (GFS gate + iteration in the y direction) and
/// LSTMSoftmax / LSTMBinarySoftmax. Time steps are processed one by one in StrideMap order
/// (y outer, x inner); in int mode the source (source_) row is quantized to int8.
fn lstm_general(x: &Tensor, g: &LstmGen, ctx: &mut Ctx) -> Tensor {
    let (h, w, ns, nf) = (x.h, x.w, g.ns, g.nf);
    let ngates = if g.is_2d { 5 } else { 4 };
    let gn = ngates * ns;
    let int = x.is_int();
    let n = h * w;
    // Input projection (bias included): a single GEMM for all t.
    let mut xproj_i: Vec<i32> = Vec::new();
    match &g.wx {
        Lin::I { a, bias, .. } => {
            let mut tmp = Vec::new();
            gemm::gemm_i8_into(a, x.i(), x.c, n, &mut tmp);
            xproj_i.resize(n * gn, 0);
            for j in 0..n {
                for r in 0..gn {
                    xproj_i[j * gn + r] = tmp[j * a.mp + r] + bias[r];
                }
            }
        }
        // float: the projection is fused into the step with the combined [x_t | source_] input (below)
        Lin::F { .. } => {}
    }
    let nr = g.wr.m_k().1; // nf + ns (+ ns)
    let (oh, ow, oc) = if g.softmax.is_some() {
        (h, w, g.no)
    } else if g.summary {
        (h, 1, ns)
    } else {
        (h, w, ns)
    };
    // LSTM::Forward: if there is a softmax the output is always float (ResizeFloat)
    let mut o = Tensor::new_like(int && g.softmax.is_none(), oh, ow, oc);
    let mut state = vec![0f32; ns];
    let mut out = vec![0f32; ns];
    let mut sm_out = vec![0f32; g.no];
    let mut states2d = vec![0f32; if g.is_2d { w * ns } else { 0 }];
    let mut outs2d = vec![0f32; if g.is_2d { w * ns } else { 0 }];
    let mut gates = vec![0f32; gn];
    let mut src_f = vec![0f32; nr];
    let mut src_i = vec![0i8; nr];
    let mut rec_i: Vec<i32> = Vec::new();
    let mut sm_q = vec![0i8; ns];
    let mut sm_acc: Vec<i32> = Vec::new();
    for y in 0..h {
        for xx in 0..w {
            let t = y * w + xx;
            // recurrent part of the source_ row: [softmax_output (nf) | curr_output | outputs[mod_t]]
            src_f[..nf].copy_from_slice(&sm_out[..nf]);
            src_f[nf..nf + ns].copy_from_slice(&out);
            if g.is_2d {
                src_f[nf + ns..nf + 2 * ns].copy_from_slice(&outs2d[xx * ns..(xx + 1) * ns]);
            }
            match &g.wr {
                Lin::I { a, scale, .. } => {
                    act::quantize_slice(&src_f, &mut src_i);
                    rec_i.resize(a.mp, 0);
                    gemm::gemm_i8(a, &src_i, nr, 1, &mut rec_i);
                    let xp = &xproj_i[t * gn..(t + 1) * gn];
                    for r in 0..gn {
                        gates[r] = (xp[r] + rec_i[r]) as f32 * scale[r];
                    }
                }
                Lin::F { .. } => {
                    // Tesseract: gate = DotProduct(source_[t], w) + bias, source_ = [x_t | nf | out | out2d]
                    let Lin::F { a, bias } = &g.wx else {
                        unreachable!("wx/wr are packed with the same type")
                    };
                    let ni = x.c;
                    let mut buf = std::mem::take(&mut ctx.xf);
                    buf.clear();
                    buf.resize(a.kp, 0.0);
                    buf[..ni].copy_from_slice(&x.f()[t * ni..(t + 1) * ni]);
                    buf[ni..ni + nr].copy_from_slice(&src_f);
                    gemm::gemm_f32(a, &buf, 1, &mut gates);
                    ctx.xf = buf;
                    for r in 0..gn {
                        gates[r] += bias[r];
                    }
                }
            }
            act::tanh_slice(&mut gates[..ns]);
            act::logistic_slice(&mut gates[ns..]);
            let (ci, rest) = gates.split_at(ns);
            let (gi, rest) = rest.split_at(ns);
            let (gf1, rest) = rest.split_at(ns);
            let (go, gfs) = rest.split_at(ns);
            for i in 0..ns {
                state[i] *= gf1[i];
            }
            if g.is_2d && y > 0 {
                // 2D: forget gates max-pool (valid_2d: there is a row above)
                let st2 = &states2d[xx * ns..(xx + 1) * ns];
                for i in 0..ns {
                    if gf1[i] < gfs[i] {
                        state[i] = gfs[i] * st2[i];
                    }
                }
            }
            // MultiplyAccumulate: out += u*v (fused where the reference contracts, act::Site::LstmCellAcc)
            cell_acc(&mut state, ci, gi);
            out.copy_from_slice(&state);
            act::tanh_slice(&mut out);
            for i in 0..ns {
                out[i] *= go[i];
            }
            if let Some((kind, lin)) = &g.softmax {
                match lin {
                    Lin::I { a, bias, scale } => {
                        // int_output->WriteTimeStepPart + ForwardTimeStep(int8*)
                        act::quantize_slice(&out, &mut sm_q);
                        sm_acc.resize(a.mp, 0);
                        gemm::gemm_i8(a, &sm_q, ns, 1, &mut sm_acc);
                        for r in 0..g.no {
                            sm_out[r] = (sm_acc[r] + bias[r]) as f32 * scale[r];
                        }
                    }
                    Lin::F { a, bias } => {
                        let mut buf = std::mem::take(&mut ctx.xf);
                        buf.clear();
                        buf.resize(a.kp, 0.0);
                        buf[..ns].copy_from_slice(&out);
                        gemm::gemm_f32(a, &buf, 1, &mut sm_out);
                        ctx.xf = buf;
                        for r in 0..g.no {
                            sm_out[r] += bias[r];
                        }
                    }
                }
                fc_activate(*kind, &mut sm_out, g.no);
                if let Data::F(v) = &mut o.d {
                    v[t * g.no..(t + 1) * g.no].copy_from_slice(&sm_out);
                }
                if g.encoded {
                    code_in_binary(g.no, nf, &mut sm_out);
                }
            } else if g.summary {
                if xx + 1 == w {
                    write_row(&mut o.d, y * ns, &out);
                }
            } else {
                write_row(&mut o.d, t * ns, &out);
            }
            if g.is_2d {
                states2d[xx * ns..(xx + 1) * ns].copy_from_slice(&state);
                outs2d[xx * ns..(xx + 1) * ns].copy_from_slice(&out);
            }
            // At the end of the line the main direction state is reset (the softmax output and the 2D state are kept).
            if xx + 1 == w {
                state.iter_mut().for_each(|v| *v = 0.0);
                out.iter_mut().for_each(|v| *v = 0.0);
            }
        }
    }
    o
}

/// functions.h CodeInBinary: turns the argmax into an nf-bit binary code (first nf elements).
fn code_in_binary(n: usize, nf: usize, v: &mut [f32]) {
    if nf == 0 || n < nf {
        return;
    }
    let (mut index, mut best) = (0usize, v[0]);
    for (i, &x) in v.iter().enumerate().take(n).skip(1) {
        if x > best {
            best = x;
            index = i;
        }
    }
    for (i, x) in v.iter_mut().take(nf).enumerate() {
        *x = if index & (1 << i) != 0 { 1.0 } else { 0.0 };
    }
}

/// NetworkIO::WriteTimeStep: on the int path it writes by quantizing.
fn write_row(d: &mut Data, off: usize, v: &[f32]) {
    match d {
        Data::I(a) => act::quantize_slice(v, &mut a[off..off + v.len()]),
        Data::F(a) => a[off..off + v.len()].copy_from_slice(v),
    }
}

fn reverse(kind: NT, x: &Tensor) -> Tensor {
    let (h, w, c) = (x.h, x.w, x.c);
    let (oh, ow) = if kind == NT::XYTranspose {
        (w, h)
    } else {
        (h, w)
    };
    let mut o = Tensor::new_like(x.is_int(), oh, ow, c);
    for y in 0..h {
        for xx in 0..w {
            let (dy, dx) = match kind {
                NT::XReversed => (y, w - 1 - xx),
                NT::YReversed => (h - 1 - y, xx),
                _ => (xx, y),
            };
            let s = (y * w + xx) * c;
            let d = (dy * ow + dx) * c;
            match (&mut o.d, &x.d) {
                (Data::I(a), Data::I(b)) => a[d..d + c].copy_from_slice(&b[s..s + c]),
                (Data::F(a), Data::F(b)) => a[d..d + c].copy_from_slice(&b[s..s + c]),
                _ => unreachable!(),
            }
        }
    }
    o
}

/// Convolve::Forward — out-of-bounds patches are filled with RNG noise like Tesseract (in the same order).
fn convolve(x: &Tensor, ni: usize, hx: usize, hy: usize, ctx: &mut Ctx) -> Tensor {
    let (h, w) = (x.h, x.w);
    let ys = 2 * hy + 1;
    let no = ni * (2 * hx + 1) * ys;
    let mut o = Tensor::new_like(x.is_int(), h, w, no);
    fn cp<T: Copy>(d: &mut [T], s: &[T]) {
        d.copy_from_slice(s)
    }
    // int8, ni=1 the inner region is filled in a separate tight loop (consumes no RNG; the RNG order of
    // boundary positions is unchanged). Output channel k = dx*ys + dy.
    let fast = ni == 1 && x.is_int() && w > 2 * hx && h > 2 * hy;
    if let (true, Data::I(a), Data::I(b)) = (fast, &mut o.d, &x.d) {
        let xs = 2 * hx + 1;
        for y in hy..h - hy {
            let rows: Vec<&[i8]> = (0..ys)
                .map(|dy| &b[(y + dy - hy) * w..(y + dy - hy + 1) * w])
                .collect();
            let orow = &mut a[(y * w + hx) * no..(y * w + w - hx) * no];
            if xs == 3 && ys == 3 {
                // 3x3 (standard models): fixed-size inner loop without bounds checks
                let (r0, r1, r2) = (rows[0], rows[1], rows[2]);
                for (i, op) in orow.chunks_exact_mut(9).enumerate() {
                    let (c0, c1, c2) = (&r0[i..i + 3], &r1[i..i + 3], &r2[i..i + 3]);
                    let v = [
                        c0[0], c1[0], c2[0], c0[1], c1[1], c2[1], c0[2], c1[2], c2[2],
                    ];
                    op.copy_from_slice(&v);
                }
                continue;
            }
            for (i, op) in orow.chunks_exact_mut(no).enumerate() {
                // xx = hx + i; source column xx + dx - hx = i + dx
                for dx in 0..xs {
                    for (dy, r) in rows.iter().enumerate() {
                        op[dx * ys + dy] = r[i + dx];
                    }
                }
            }
        }
    }
    for y in 0..h {
        for xx in 0..w {
            let t = (y * w + xx) * no;
            let interior = xx >= hx && xx + hx < w && y >= hy && y + hy < h;
            if interior && fast {
                continue;
            }
            let mut out_ix = 0;
            for dx in -(hx as isize)..=hx as isize {
                let sx = xx as isize + dx;
                if !interior && (sx < 0 || sx >= w as isize) {
                    randomize(&mut o.d, t + out_ix, ys * ni, &mut ctx.rng);
                } else {
                    let mut out_iy = out_ix;
                    for dy in -(hy as isize)..=hy as isize {
                        let sy = y as isize + dy;
                        if !interior && (sy < 0 || sy >= h as isize) {
                            randomize(&mut o.d, t + out_iy, ni, &mut ctx.rng);
                        } else {
                            let s = (sy as usize * w + sx as usize) * ni;
                            let d = t + out_iy;
                            match (&mut o.d, &x.d) {
                                (Data::I(a), Data::I(b)) => cp(&mut a[d..d + ni], &b[s..s + ni]),
                                (Data::F(a), Data::F(b)) => cp(&mut a[d..d + ni], &b[s..s + ni]),
                                _ => unreachable!(),
                            }
                        }
                        out_iy += ni;
                    }
                }
                out_ix += ys * ni;
            }
        }
    }
    o
}

fn randomize(d: &mut Data, off: usize, n: usize, rng: &mut TRand) {
    match d {
        Data::I(v) => {
            (0..n).for_each(|i| v[off + i] = act::round_f64(rng.signed_rand(127.0)) as i8)
        }
        Data::F(v) => (0..n).for_each(|i| v[off + i] = rng.signed_rand(1.0) as f32),
    }
}

fn maxpool(x: &Tensor, sx: usize, sy: usize) -> Tensor {
    fn run<T: Copy + PartialOrd>(
        src: &[T],
        h: usize,
        w: usize,
        c: usize,
        sx: usize,
        sy: usize,
        dst: &mut [T],
    ) {
        let (oh, ow) = (h / sy, w / sx);
        for oy in 0..oh {
            for ox in 0..ow {
                let d = &mut dst[(oy * ow + ox) * c..(oy * ow + ox + 1) * c];
                let s0 = (oy * sy * w + ox * sx) * c;
                d.copy_from_slice(&src[s0..s0 + c]);
                for yy in 0..sy {
                    for xx in 0..sx {
                        let s = ((oy * sy + yy) * w + ox * sx + xx) * c;
                        for (a, &b) in d.iter_mut().zip(&src[s..s + c]) {
                            if *a < b {
                                *a = b;
                            }
                        }
                    }
                }
            }
        }
    }
    // int8: branchless max, the compiler turns it into SIMD (same result: element-wise maximum)
    fn run_i8(src: &[i8], h: usize, w: usize, c: usize, sx: usize, sy: usize, dst: &mut [i8]) {
        let (oh, ow) = (h / sy, w / sx);
        for oy in 0..oh {
            for ox in 0..ow {
                let d = &mut dst[(oy * ow + ox) * c..(oy * ow + ox + 1) * c];
                let s0 = (oy * sy * w + ox * sx) * c;
                d.copy_from_slice(&src[s0..s0 + c]);
                for yy in 0..sy {
                    let row = ((oy * sy + yy) * w + ox * sx) * c;
                    for (a, &b) in d.iter_mut().zip(
                        &src[row..row + sx * c]
                            .chunks_exact(c)
                            .fold([i8::MIN; 64], |mut m, ch| {
                                for k in 0..c {
                                    m[k] = m[k].max(ch[k]);
                                }
                                m
                            })[..c],
                    ) {
                        *a = (*a).max(b);
                    }
                }
            }
        }
    }
    let (oh, ow, c) = (x.h / sy, x.w / sx, x.c);
    let mut o = Tensor::new_like(x.is_int(), oh, ow, c);
    match (&mut o.d, &x.d) {
        (Data::I(a), Data::I(b)) if c <= 64 => run_i8(b, x.h, x.w, c, sx, sy, a),
        (Data::I(a), Data::I(b)) => run(b, x.h, x.w, c, sx, sy, a),
        (Data::F(a), Data::F(b)) => run(b, x.h, x.w, c, sx, sy, a),
        _ => unreachable!(),
    }
    o
}

/// 1D LSTM (single input): the single-input form of [`lstm_multi`].
fn lstm(x: &Tensor, summary: bool, ns: usize, wx: &Lin, wh: &Lin) -> Tensor {
    lstm_multi(&[x], summary, ns, wx, wh)
        .pop()
        .expect("single output")
}

/// 1D LSTM, several independent inputs (lines) together. Each line (y) of each input is an independent
/// sequence along x; all sequences are advanced at the same time:
///   gates[r] = Wx·x[r][t] (a single GEMM for all t, beforehand) + Wh·h[r] (per-step GEMM over the active rows) + bias
/// Inputs are ordered by decreasing width: at step t the sequences still running form a prefix and the
/// recurrent product is applied only to that prefix (GEMM instead of GEMV). In the GEMM kernels each (row,
/// column) result is independent of the column count (int: exact; f32: same summation order), so each
/// input's result is bit-exact with running it alone.
fn lstm_multi(xs: &[&Tensor], summary: bool, ns: usize, wx: &Lin, wh: &Lin) -> Vec<Tensor> {
    let g4 = 4 * ns;
    // decreasing by width (ties keep input order) ordering; row offsets
    let mut order: Vec<usize> = (0..xs.len()).collect();
    order.sort_by(|&a, &b| xs[b].w.cmp(&xs[a].w));
    let mut row0 = vec![0usize; xs.len() + 1]; // row start in the order sequence
    for (k, &i) in order.iter().enumerate() {
        row0[k + 1] = row0[k] + xs[i].h;
    }
    let rows = row0[xs.len()];
    let wmax = order.first().map_or(0, |&i| xs[i].w);
    // number of active inputs (w > t) at step t: prefix of order
    let active_at = |t: usize| order.iter().take_while(|&&i| xs[i].w > t).count();
    let mut outs: Vec<Tensor> = xs
        .iter()
        .map(|x| Tensor::new_like(x.is_int(), x.h, if summary { 1 } else { x.w }, ns))
        .collect();
    match (wx, wh) {
        (Lin::I { a: ax, bias, .. }, Lin::I { a, scale, .. }) => {
            let mut state = vec![0f32; rows * ns];
            let mut outv = vec![0f32; rows * ns];
            let mut gates = vec![0f32; rows * g4];
            // 1) Input projection (bias included): a single GEMM for all (y, t) per input; row stride ax.mp
            let xproj: Vec<Vec<i32>> = xs
                .iter()
                .map(|x| {
                    let mut p = Vec::new();
                    gemm::gemm_i8_into(ax, x.i(), x.c, x.h * x.w, &mut p);
                    for row in p.chunks_exact_mut(ax.mp) {
                        for (v, &b) in row[..g4].iter_mut().zip(&bias[..g4]) {
                            *v += b;
                        }
                    }
                    p
                })
                .collect();
            let xs_i = ax.mp;
            let mut hq = vec![0i8; rows * ns];
            let mut rec = vec![0i32; rows * a.mp];
            let scale = &scale[..g4];
            for t in 0..wmax {
                let na = active_at(t);
                let nr = row0[na];
                gemm::gemm_i8(a, &hq[..nr * ns], ns, nr, &mut rec[..nr * a.mp]);
                for (k, &i) in order[..na].iter().enumerate() {
                    let (x, xp) = (xs[i], &xproj[i]);
                    for y in 0..x.h {
                        let r = row0[k] + y;
                        let xo = (y * x.w + t) * xs_i;
                        let (xv, rv) = (&xp[xo..xo + g4], &rec[r * a.mp..r * a.mp + g4]);
                        for (((g, &xv), &rv), &s) in gates[r * g4..(r + 1) * g4]
                            .iter_mut()
                            .zip(xv)
                            .zip(rv)
                            .zip(scale)
                        {
                            *g = (xv + rv) as f32 * s;
                        }
                    }
                }
                step(
                    &mut gates[..nr * g4],
                    &mut state[..nr * ns],
                    &mut outv[..nr * ns],
                    nr,
                    ns,
                );
                act::quantize_slice(&outv[..nr * ns], &mut hq[..nr * ns]);
                // output: the quantized hq is already the same value as with NetworkIO::WriteTimeStep
                for (k, &i) in order[..na].iter().enumerate() {
                    let x = xs[i];
                    if summary && t + 1 != x.w {
                        continue;
                    }
                    let (ow, col) = if summary { (1, 0) } else { (x.w, t) };
                    let Data::I(ov) = &mut outs[i].d else {
                        unreachable!("int input -> int output")
                    };
                    for y in 0..x.h {
                        let (d, r) = ((y * ow + col) * ns, row0[k] + y);
                        ov[d..d + ns].copy_from_slice(&hq[r * ns..(r + 1) * ns]);
                    }
                }
            }
        }
        (Lin::F { a, bias }, Lin::F { a: ah, .. }) => {
            let _ = (&row0, rows, wmax, active_at);
            lstm_multi_f32(
                xs,
                &order,
                LstmDir::Normal,
                summary,
                ns,
                a,
                ah,
                bias,
                &mut outs,
            );
        }
        _ => unreachable!("wx/wh are packed with the same type"),
    }
    outs
}

#[inline]
fn step(gates: &mut [f32], state: &mut [f32], outv: &mut [f32], h: usize, ns: usize) {
    for y in 0..h {
        let st = &mut state[y * ns..(y + 1) * ns];
        let ov = &mut outv[y * ns..(y + 1) * ns];
        let gm = &mut gates[y * 4 * ns..(y + 1) * 4 * ns];
        act::tanh_slice(&mut gm[..ns]);
        act::logistic_slice(&mut gm[ns..]);
        let (ci, rest) = gm.split_at(ns);
        let (gi, rest) = rest.split_at(ns);
        let (gf, go) = rest.split_at(ns);
        cell_step(st, ov, ci, gi, gf);
        act::tanh_slice(ov);
        for (o, &g) in ov.iter_mut().zip(go) {
            *o *= g;
        }
    }
}

/// One element of functions.h MultiplyAccumulate: `acc + u*v`, contracted (`F`) or not. The decision
/// ([`act::Site::LstmCellAcc`]: arm64 clang/GCC and an x86-64-v3 GCC build contract, a baseline x86-64 build
/// does not) is taken once per slice by the callers below, so each loop body is branch-free and vectorizes
/// as before; on aarch64 it is a compile-time constant.
#[inline(always)]
fn mul_acc<const F: bool>(acc: f32, u: f32, v: f32) -> f32 {
    if F { u.mul_add(v, acc) } else { acc + u * v }
}

/// `state[i] = clamp(state[i] + ci[i] * gi[i], ±100)` (LSTM cell update, per-element 1D path).
#[inline(always)]
fn cell_acc_n<const F: bool>(state: &mut [f32], ci: &[f32], gi: &[f32]) {
    for ((s, &c), &g) in state.iter_mut().zip(ci).zip(gi) {
        *s = mul_acc::<F>(*s, c, g).clamp(-100.0, 100.0);
    }
}

/// Cell update + copy to the output: `v = clamp(st*f + c*ig, ±100)`; MultiplyVectorsInPlace (st*f) is a
/// separate rounding, MultiplyAccumulate (+= c*ig) follows [`mul_acc`].
#[inline(always)]
fn cell_step_n<const F: bool>(st: &mut [f32], ov: &mut [f32], ci: &[f32], gi: &[f32], gf: &[f32]) {
    for ((((s, o), &c), &ig), &f) in st.iter_mut().zip(ov.iter_mut()).zip(ci).zip(gi).zip(gf) {
        let v = mul_acc::<F>(*s * f, c, ig).clamp(-100.0, 100.0);
        *s = v;
        *o = v;
    }
}

/// x86-64 instances with hardware FMA for the contracted case (a v3 reference); without `fma` a fused
/// `mul_add` would be a libm call per element.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "fma")]
unsafe fn cell_acc_fma(state: &mut [f32], ci: &[f32], gi: &[f32]) {
    cell_acc_n::<true>(state, ci, gi)
}
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "fma")]
unsafe fn cell_step_fma(st: &mut [f32], ov: &mut [f32], ci: &[f32], gi: &[f32], gf: &[f32]) {
    cell_step_n::<true>(st, ov, ci, gi, gf)
}

fn cell_acc(state: &mut [f32], ci: &[f32], gi: &[f32]) {
    if !act::fused(act::Site::LstmCellAcc) {
        return cell_acc_n::<false>(state, ci, gi);
    }
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("fma") {
        // SAFETY: the CPU has FMA.
        return unsafe { cell_acc_fma(state, ci, gi) };
    }
    cell_acc_n::<true>(state, ci, gi)
}

fn cell_step(st: &mut [f32], ov: &mut [f32], ci: &[f32], gi: &[f32], gf: &[f32]) {
    if !act::fused(act::Site::LstmCellAcc) {
        return cell_step_n::<false>(st, ov, ci, gi, gf);
    }
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("fma") {
        // SAFETY: the CPU has FMA.
        return unsafe { cell_step_fma(st, ov, ci, gi, gf) };
    }
    cell_step_n::<true>(st, ov, ci, gi, gf)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LstmDir {
    Normal,
    XReversed,
    XYTranspose,
}

#[allow(clippy::too_many_arguments)]
fn lstm_multi_f32_dir(
    xs: &[&Tensor],
    dir: LstmDir,
    summary: bool,
    ns: usize,
    ax: &PackedF32,
    ah: &PackedF32,
    bias: &[f32],
) -> Vec<Tensor> {
    let mut order: Vec<usize> = (0..xs.len()).collect();
    order.sort_by(|&a, &b| {
        let la = if dir == LstmDir::XYTranspose {
            xs[a].h
        } else {
            xs[a].w
        };
        let lb = if dir == LstmDir::XYTranspose {
            xs[b].h
        } else {
            xs[b].w
        };
        lb.cmp(&la)
    });
    let mut outs: Vec<Tensor> = xs
        .iter()
        .map(|x| {
            let (oh, ow) = match dir {
                LstmDir::XYTranspose => (if summary { 1 } else { x.h }, x.w),
                LstmDir::Normal | LstmDir::XReversed => (x.h, if summary { 1 } else { x.w }),
            };
            Tensor::new_like(false, oh, ow, ns)
        })
        .collect();
    lstm_multi_f32(xs, &order, dir, summary, ns, ax, ah, bias, &mut outs);
    outs
}

/// Unified 1D float LSTM across all targets: time-tiled `Wx * X` GEMM + accumulate-in-place
/// `Wh * H` GEMM (post-dot bias) + fused SIMD gate/state/output update.
/// Directly indexes `XReversed` and `XYTranspose` inputs/outputs to eliminate tensor copies.
#[allow(clippy::too_many_arguments)]
fn lstm_multi_f32(
    xs: &[&Tensor],
    order: &[usize],
    dir: LstmDir,
    summary: bool,
    ns: usize,
    ax: &PackedF32,
    ah: &PackedF32,
    bias: &[f32],
    outs: &mut [Tensor],
) {
    struct Seq {
        idx: usize,
        y: usize,
        len: usize,
        stride_w: usize,
        ni: usize,
    }
    let g4 = 4 * ns;
    let g4p = ax.mp;
    let total_rows: usize = order
        .iter()
        .map(|&i| {
            if dir == LstmDir::XYTranspose {
                xs[i].w
            } else {
                xs[i].h
            }
        })
        .sum();
    let mut seqs = Vec::with_capacity(total_rows);
    for &i in order {
        let x = xs[i];
        if x.w == 0 || x.h == 0 {
            continue;
        }
        let (nrows, len) = if dir == LstmDir::XYTranspose {
            (x.w, x.h)
        } else {
            (x.h, x.w)
        };
        for y in 0..nrows {
            seqs.push(Seq {
                idx: i,
                y,
                len,
                stride_w: x.w,
                ni: x.c,
            });
        }
    }
    if seqs.is_empty() {
        return;
    }
    const K_GROUP: usize = 64;
    const K_MAX_TIME_TILE: usize = 16;
    let mut state = Vec::<f32>::new();
    let mut outv = Vec::<f32>::new();
    let mut pre = Vec::<f32>::new();
    let mut x_ptrs = Vec::<*const f32>::with_capacity(K_GROUP * K_MAX_TIME_TILE);
    let mut col_off = [0usize; K_MAX_TIME_TILE];
    let mut act_at = [0usize; K_MAX_TIME_TILE];
    let wx_bytes = ax.mp * ax.k * 4;
    let mut g0 = 0;
    while g0 < seqs.len() {
        let ng = (seqs.len() - g0).min(K_GROUP);
        let group = &seqs[g0..g0 + ng];
        // Keep `pre` L1-resident when `Wx` already fits in L1 (e.g. L2 XYTranspose 256x16 = 16 KB)
        // so `pre` does not evict `Wh` and the 64 KB activation tables between timesteps.
        let time_tile = if wx_bytes <= 32_768 {
            let step_bytes = (ng * g4p * 4).max(1);
            (65_536 / step_bytes).clamp(1, K_MAX_TIME_TILE)
        } else if ng >= 32 {
            8
        } else {
            K_MAX_TIME_TILE
        };
        let max_len = group[0].len;
        state.clear();
        state.resize(ng * ns, 0.0);
        outv.clear();
        outv.resize(ng * ns, 0.0);
        let mut t0 = 0;
        while t0 < max_len {
            let tile_len = time_tile.min(max_len - t0);
            x_ptrs.clear();
            for dt in 0..tile_len {
                let t = t0 + dt;
                col_off[dt] = x_ptrs.len();
                let mut a = 0;
                while a < ng && group[a].len > t {
                    let s = &group[a];
                    let xf = xs[s.idx].f();
                    let elem = match dir {
                        LstmDir::Normal => s.y * s.stride_w + t,
                        LstmDir::XReversed => s.y * s.stride_w + (s.len - 1 - t),
                        LstmDir::XYTranspose => t * s.stride_w + s.y,
                    };
                    x_ptrs.push(unsafe { xf.as_ptr().add(elem * s.ni) });
                    a += 1;
                }
                act_at[dt] = a;
            }
            let total_cols = x_ptrs.len();
            pre.resize(total_cols * g4p, 0.0);
            let fuse_t0_bias = t0 == 0 && tile_len == 1;
            let wx_bias = if fuse_t0_bias { Some(bias) } else { None };
            // SAFETY: every pointer in `x_ptrs` points to at least `ni == ax.k` floats inside `xs`.
            unsafe { gemm::gemm_f32_rows(ax, wx_bias, &x_ptrs, &mut pre, g4p, false) };
            for dt in 0..tile_len {
                let t = t0 + dt;
                let a = act_at[dt];
                let gates_t = &mut pre[col_off[dt] * g4p..(col_off[dt] + a) * g4p];
                if t == 0 {
                    if !fuse_t0_bias {
                        for row in gates_t.chunks_exact_mut(g4p) {
                            for (v, &b) in row[..g4].iter_mut().zip(&bias[..g4]) {
                                *v += b;
                            }
                        }
                    }
                } else {
                    gemm::gemm_f32_strided(
                        ah,
                        Some(bias),
                        &outv[..a * ns],
                        ns,
                        a,
                        gates_t,
                        g4p,
                        true,
                    );
                }
                for (s_idx, seq) in group[..a].iter().enumerate() {
                    let gm = &gates_t[s_idx * g4p..s_idx * g4p + g4];
                    act::fused_lstm_step(
                        &gm[..ns],
                        &gm[ns..2 * ns],
                        &gm[2 * ns..3 * ns],
                        &gm[3 * ns..4 * ns],
                        &mut state[s_idx * ns..(s_idx + 1) * ns],
                        &mut outv[s_idx * ns..(s_idx + 1) * ns],
                    );
                    if summary && t + 1 != seq.len {
                        continue;
                    }
                    let d = match dir {
                        LstmDir::Normal => {
                            let ow = if summary { 1 } else { seq.len };
                            let col = if summary { 0 } else { t };
                            (seq.y * ow + col) * ns
                        }
                        LstmDir::XReversed => {
                            let ow = if summary { 1 } else { seq.len };
                            let col = if summary { 0 } else { seq.len - 1 - t };
                            (seq.y * ow + col) * ns
                        }
                        LstmDir::XYTranspose => {
                            let row = if summary { 0 } else { t };
                            (row * seq.stride_w + seq.y) * ns
                        }
                    };
                    let Data::F(ov) = &mut outs[seq.idx].d else {
                        unreachable!("float LSTM output")
                    };
                    ov[d..d + ns].copy_from_slice(&outv[s_idx * ns..(s_idx + 1) * ns]);
                }
            }
            t0 += tile_len;
        }
        g0 += ng;
    }
}

#[inline]
fn fill_conv3x3_border(
    src: &[f32],
    h: usize,
    w: usize,
    y: usize,
    x: usize,
    rng: &mut TRand,
) -> [f32; 9] {
    let mut v = [0.0f32; 9];
    let mut out_ix = 0;
    for dx in -1isize..=1 {
        let sx = x as isize + dx;
        if sx < 0 || sx >= w as isize {
            v[out_ix] = rng.signed_rand(1.0) as f32;
            v[out_ix + 1] = rng.signed_rand(1.0) as f32;
            v[out_ix + 2] = rng.signed_rand(1.0) as f32;
        } else {
            let sxu = sx as usize;
            for dy in -1isize..=1 {
                let sy = y as isize + dy;
                v[out_ix + (dy + 1) as usize] = if sy < 0 || sy >= h as isize {
                    rng.signed_rand(1.0) as f32
                } else {
                    src[sy as usize * w + sxu]
                };
            }
        }
        out_ix += 3;
    }
    v
}

#[inline]
fn consume_conv3x3_border_rng(h: usize, w: usize, y: usize, x: usize, rng: &mut TRand) {
    if x > 0 && x + 1 < w && y > 0 && y + 1 < h {
        return;
    }
    for dx in -1isize..=1 {
        let sx = x as isize + dx;
        if sx < 0 || sx >= w as isize {
            let _ = rng.signed_rand(1.0);
            let _ = rng.signed_rand(1.0);
            let _ = rng.signed_rand(1.0);
        } else {
            for dy in -1isize..=1 {
                let sy = y as isize + dy;
                if sy < 0 || sy >= h as isize {
                    let _ = rng.signed_rand(1.0);
                }
            }
        }
    }
}

/// Bit-exact fusion of `Convolve(ni=1, 3x3) -> FC(Tanh, 9->no, float) -> Maxpool(sx, sy)`.
/// Uses `max(tanh(z)) == tanh(max(z))`, eliminating intermediate buffers and `(sx*sy - 1)/(sx*sy)`
/// of `tanh` calls while preserving exact border RNG order and per-architecture dot rounding.
fn conv3x3_tanh_maxpool(
    x: &Tensor,
    no: usize,
    sx: usize,
    sy: usize,
    lin: &Lin,
    ctx: &mut Ctx,
) -> Tensor {
    let (h, w) = (x.h, x.w);
    let (oh, ow) = (h / sy, w / sx);
    let src = x.f();
    let Lin::F { a, bias } = lin else {
        unreachable!("Conv3x3TanhMaxpool only fuses float FC")
    };
    let mut out = vec![0.0f32; oh * ow * no];

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if no == 16 {
        use core::arch::wasm32::*;
        let wp0 = a.w.as_ptr();
        let wp1 = unsafe { wp0.add(4 * 9) };
        let wp2 = unsafe { wp0.add(8 * 9) };
        let wp3 = unsafe { wp0.add(12 * 9) };
        let b0 = unsafe { v128_load(bias.as_ptr().cast()) };
        let b1 = unsafe { v128_load(bias.as_ptr().add(4).cast()) };
        let b2 = unsafe { v128_load(bias.as_ptr().add(8).cast()) };
        let b3 = unsafe { v128_load(bias.as_ptr().add(12).cast()) };
        let zero = f32x4_splat(0.0);
        let tanh_tp = act::TANH_P.as_ptr().cast::<u64>();
        let mut row_max = std::mem::take(&mut ctx.accf);
        row_max.resize(ow * 16, 0.0);
        let eval16 = |v: &[f32; 9]| -> (v128, v128, v128, v128) {
            let (mut a0, mut a1, mut a2, mut a3) = (zero, zero, zero, zero);
            for (k, &vk) in v.iter().enumerate() {
                let vx = f32x4_splat(vk);
                unsafe {
                    a0 = f32x4_add(a0, f32x4_mul(v128_load(wp0.add(k * 4).cast()), vx));
                    a1 = f32x4_add(a1, f32x4_mul(v128_load(wp1.add(k * 4).cast()), vx));
                    a2 = f32x4_add(a2, f32x4_mul(v128_load(wp2.add(k * 4).cast()), vx));
                    a3 = f32x4_add(a3, f32x4_mul(v128_load(wp3.add(k * 4).cast()), vx));
                }
            }
            (
                f32x4_add(a0, b0),
                f32x4_add(a1, b1),
                f32x4_add(a2, b2),
                f32x4_add(a3, b3),
            )
        };
        for oy in 0..oh {
            let y0 = oy * sy;
            for y in y0..y0 + sy {
                let y_interior = y > 0 && y + 1 < h;
                let first_row = y == y0;
                let (rm1, r0, rp1) = if y_interior {
                    (
                        &src[(y - 1) * w..y * w],
                        &src[y * w..(y + 1) * w],
                        &src[(y + 1) * w..(y + 2) * w],
                    )
                } else {
                    (&src[..0], &src[..0], &src[..0])
                };
                let interior_end = if y_interior && ow > 2 && w > 2 {
                    ((w - 2) / sx).min(ow)
                } else {
                    0
                };
                let interior_start = 1usize;
                if interior_start < interior_end {
                    let rm1p = rm1.as_ptr();
                    let r0p = r0.as_ptr();
                    let rp1p = rp1.as_ptr();
                    let mut do_wasm_border = |row_max: &mut [f32], ox: usize| {
                        let x0 = ox * sx;
                        let rm = unsafe { row_max.as_mut_ptr().add(ox * 16) };
                        let (mut m0, mut m1, mut m2, mut m3) = (zero, zero, zero, zero);
                        for px in x0..x0 + sx {
                            let v = if px > 0 && px + 1 < w {
                                [
                                    rm1[px - 1],
                                    r0[px - 1],
                                    rp1[px - 1],
                                    rm1[px],
                                    r0[px],
                                    rp1[px],
                                    rm1[px + 1],
                                    r0[px + 1],
                                    rp1[px + 1],
                                ]
                            } else {
                                fill_conv3x3_border(src, h, w, y, px, &mut ctx.rng)
                            };
                            let (a0, a1, a2, a3) = eval16(&v);
                            if px == x0 {
                                if first_row {
                                    (m0, m1, m2, m3) = (a0, a1, a2, a3);
                                } else {
                                    unsafe {
                                        m0 = f32x4_pmax(v128_load(rm.cast()), a0);
                                        m1 = f32x4_pmax(v128_load(rm.add(4).cast()), a1);
                                        m2 = f32x4_pmax(v128_load(rm.add(8).cast()), a2);
                                        m3 = f32x4_pmax(v128_load(rm.add(12).cast()), a3);
                                    }
                                }
                            } else {
                                m0 = f32x4_pmax(m0, a0);
                                m1 = f32x4_pmax(m1, a1);
                                m2 = f32x4_pmax(m2, a2);
                                m3 = f32x4_pmax(m3, a3);
                            }
                        }
                        unsafe {
                            v128_store(rm.cast(), m0);
                            v128_store(rm.add(4).cast(), m1);
                            v128_store(rm.add(8).cast(), m2);
                            v128_store(rm.add(12).cast(), m3);
                        }
                    };
                    for ox in 0..interior_start {
                        do_wasm_border(&mut row_max, ox);
                    }
                    for ox in interior_start..interior_end {
                        let x0 = ox * sx;
                        let rm = unsafe { row_max.as_mut_ptr().add(ox * 16) };
                        let (mut m0, mut m1, mut m2, mut m3) = if first_row {
                            (zero, zero, zero, zero)
                        } else {
                            unsafe {
                                (
                                    v128_load(rm.cast()),
                                    v128_load(rm.add(4).cast()),
                                    v128_load(rm.add(8).cast()),
                                    v128_load(rm.add(12).cast()),
                                )
                            }
                        };
                        for px in x0..x0 + sx {
                            let (mut a0, mut a1, mut a2, mut a3) = (zero, zero, zero, zero);
                            macro_rules! tap_w {
                                ($k:expr, $ptr:expr) => {
                                    let vx = v128_load32_splat($ptr.cast());
                                    a0 = f32x4_add(
                                        a0,
                                        f32x4_mul(v128_load(wp0.add($k * 4).cast()), vx),
                                    );
                                    a1 = f32x4_add(
                                        a1,
                                        f32x4_mul(v128_load(wp1.add($k * 4).cast()), vx),
                                    );
                                    a2 = f32x4_add(
                                        a2,
                                        f32x4_mul(v128_load(wp2.add($k * 4).cast()), vx),
                                    );
                                    a3 = f32x4_add(
                                        a3,
                                        f32x4_mul(v128_load(wp3.add($k * 4).cast()), vx),
                                    );
                                };
                            }
                            unsafe {
                                tap_w!(0, rm1p.add(px - 1));
                                tap_w!(1, r0p.add(px - 1));
                                tap_w!(2, rp1p.add(px - 1));
                                tap_w!(3, rm1p.add(px));
                                tap_w!(4, r0p.add(px));
                                tap_w!(5, rp1p.add(px));
                                tap_w!(6, rm1p.add(px + 1));
                                tap_w!(7, r0p.add(px + 1));
                                tap_w!(8, rp1p.add(px + 1));
                            }
                            a0 = f32x4_add(a0, b0);
                            a1 = f32x4_add(a1, b1);
                            a2 = f32x4_add(a2, b2);
                            a3 = f32x4_add(a3, b3);
                            if first_row && px == x0 {
                                (m0, m1, m2, m3) = (a0, a1, a2, a3);
                            } else {
                                m0 = f32x4_pmax(m0, a0);
                                m1 = f32x4_pmax(m1, a1);
                                m2 = f32x4_pmax(m2, a2);
                                m3 = f32x4_pmax(m3, a3);
                            }
                        }
                        unsafe {
                            v128_store(rm.cast(), m0);
                            v128_store(rm.add(4).cast(), m1);
                            v128_store(rm.add(8).cast(), m2);
                            v128_store(rm.add(12).cast(), m3);
                        }
                    }
                    for ox in interior_end..ow {
                        do_wasm_border(&mut row_max, ox);
                    }
                } else {
                    for ox in 0..ow {
                        let x0 = ox * sx;
                        let rm = unsafe { row_max.as_mut_ptr().add(ox * 16) };
                        let (mut m0, mut m1, mut m2, mut m3) = (zero, zero, zero, zero);
                        for px in x0..x0 + sx {
                            let v = if y_interior && px > 0 && px + 1 < w {
                                [
                                    rm1[px - 1],
                                    r0[px - 1],
                                    rp1[px - 1],
                                    rm1[px],
                                    r0[px],
                                    rp1[px],
                                    rm1[px + 1],
                                    r0[px + 1],
                                    rp1[px + 1],
                                ]
                            } else {
                                fill_conv3x3_border(src, h, w, y, px, &mut ctx.rng)
                            };
                            let (a0, a1, a2, a3) = eval16(&v);
                            if px == x0 {
                                if first_row {
                                    (m0, m1, m2, m3) = (a0, a1, a2, a3);
                                } else {
                                    unsafe {
                                        m0 = f32x4_pmax(v128_load(rm.cast()), a0);
                                        m1 = f32x4_pmax(v128_load(rm.add(4).cast()), a1);
                                        m2 = f32x4_pmax(v128_load(rm.add(8).cast()), a2);
                                        m3 = f32x4_pmax(v128_load(rm.add(12).cast()), a3);
                                    }
                                }
                            } else {
                                m0 = f32x4_pmax(m0, a0);
                                m1 = f32x4_pmax(m1, a1);
                                m2 = f32x4_pmax(m2, a2);
                                m3 = f32x4_pmax(m3, a3);
                            }
                        }
                        unsafe {
                            v128_store(rm.cast(), m0);
                            v128_store(rm.add(4).cast(), m1);
                            v128_store(rm.add(8).cast(), m2);
                            v128_store(rm.add(12).cast(), m3);
                        }
                    }
                }
                for px in ow * sx..w {
                    consume_conv3x3_border_rng(h, w, y, px, &mut ctx.rng);
                }
            }
            let out_row = unsafe { out.as_mut_ptr().add(oy * ow * 16) };
            for ox in 0..ow {
                unsafe {
                    let rm = row_max.as_ptr().add(ox * 16);
                    let dst = out_row.add(ox * 16);
                    v128_store(
                        dst.cast(),
                        act::eval4_wasm::<false>(v128_load(rm.cast()), tanh_tp),
                    );
                    v128_store(
                        dst.add(4).cast(),
                        act::eval4_wasm::<false>(v128_load(rm.add(4).cast()), tanh_tp),
                    );
                    v128_store(
                        dst.add(8).cast(),
                        act::eval4_wasm::<false>(v128_load(rm.add(8).cast()), tanh_tp),
                    );
                    v128_store(
                        dst.add(12).cast(),
                        act::eval4_wasm::<false>(v128_load(rm.add(12).cast()), tanh_tp),
                    );
                }
            }
        }
        for y in oh * sy..h {
            for px in 0..w {
                consume_conv3x3_border_rng(h, w, y, px, &mut ctx.rng);
            }
        }
        ctx.accf = row_max;
        return Tensor {
            h: oh,
            w: ow,
            c: no,
            d: Data::F(out),
        };
    }

    // Generic / native fused path: eliminates intermediate Convolve + FC tensors and (sx*sy-1)/(sx*sy) tanh calls.
    let mut row_max = std::mem::take(&mut ctx.accf);
    row_max.resize(ow * no, 0.0);
    let mut tmp = vec![0.0f32; a.mp];
    for oy in 0..oh {
        let y0 = oy * sy;
        for y in y0..y0 + sy {
            let y_interior = y > 0 && y + 1 < h;
            let first_row = y == y0;
            let (rm1, r0, rp1) = if y_interior {
                (
                    &src[(y - 1) * w..y * w],
                    &src[y * w..(y + 1) * w],
                    &src[(y + 1) * w..(y + 2) * w],
                )
            } else {
                (&src[..0], &src[..0], &src[..0])
            };
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            let native_interior = if no == 16 && y_interior && ow > 2 && w > 2 {
                let interior_end = ((w - 2) / sx).min(ow);
                let interior_start = 1usize;
                if interior_start < interior_end {
                    Some((interior_start, interior_end))
                } else {
                    None
                }
            } else {
                None
            };
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            if let Some((interior_start, interior_end)) = native_interior {
                let mut do_border = |row_max: &mut [f32], ox: usize| {
                    let x0 = ox * sx;
                    let rm = &mut row_max[ox * 16..(ox + 1) * 16];
                    for px in x0..x0 + sx {
                        let v = if px > 0 && px + 1 < w {
                            [
                                rm1[px - 1],
                                r0[px - 1],
                                rp1[px - 1],
                                rm1[px],
                                r0[px],
                                rp1[px],
                                rm1[px + 1],
                                r0[px + 1],
                                rp1[px + 1],
                            ]
                        } else {
                            fill_conv3x3_border(src, h, w, y, px, &mut ctx.rng)
                        };
                        let mut tmp16 = [0.0f32; 16];
                        gemm::eval_conv3x3_16_f32(a, bias, &v, &mut tmp16);
                        if first_row && px == x0 {
                            rm.copy_from_slice(&tmp16);
                        } else {
                            for (m, &val) in rm.iter_mut().zip(&tmp16) {
                                if *m < val {
                                    *m = val;
                                }
                            }
                        }
                    }
                };
                for ox in 0..interior_start {
                    do_border(&mut row_max, ox);
                }
                if gemm::conv3x3_16_interior_row_native(
                    a,
                    bias,
                    rm1,
                    r0,
                    rp1,
                    interior_start,
                    interior_end,
                    sx,
                    first_row,
                    &mut row_max,
                ) {
                    for ox in interior_end..ow {
                        do_border(&mut row_max, ox);
                    }
                    for px in ow * sx..w {
                        consume_conv3x3_border_rng(h, w, y, px, &mut ctx.rng);
                    }
                    continue;
                }
                for ox in interior_start..ow {
                    do_border(&mut row_max, ox);
                }
                for px in ow * sx..w {
                    consume_conv3x3_border_rng(h, w, y, px, &mut ctx.rng);
                }
                continue;
            }
            for ox in 0..ow {
                let x0 = ox * sx;
                let rm = &mut row_max[ox * no..(ox + 1) * no];
                for px in x0..x0 + sx {
                    let v = if y_interior && px > 0 && px + 1 < w {
                        [
                            rm1[px - 1],
                            r0[px - 1],
                            rp1[px - 1],
                            rm1[px],
                            r0[px],
                            rp1[px],
                            rm1[px + 1],
                            r0[px + 1],
                            rp1[px + 1],
                        ]
                    } else {
                        fill_conv3x3_border(src, h, w, y, px, &mut ctx.rng)
                    };
                    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
                    if no == 16 {
                        let mut tmp16 = [0.0f32; 16];
                        gemm::eval_conv3x3_16_f32(a, bias, &v, &mut tmp16);
                        if first_row && px == x0 {
                            rm.copy_from_slice(&tmp16);
                        } else {
                            for (m, &val) in rm.iter_mut().zip(&tmp16) {
                                if *m < val {
                                    *m = val;
                                }
                            }
                        }
                        continue;
                    }
                    gemm::gemm_f32_strided(a, Some(bias), &v, 9, 1, &mut tmp, a.mp, false);
                    if first_row && px == x0 {
                        rm.copy_from_slice(&tmp[..no]);
                    } else {
                        for (m, &val) in rm.iter_mut().zip(&tmp[..no]) {
                            if *m < val {
                                *m = val;
                            }
                        }
                    }
                }
            }
            for px in ow * sx..w {
                consume_conv3x3_border_rng(h, w, y, px, &mut ctx.rng);
            }
        }
        let dst_row = &mut out[oy * ow * no..(oy + 1) * ow * no];
        dst_row.copy_from_slice(&row_max[..ow * no]);
        act::tanh_slice(dst_row);
    }
    for y in oh * sy..h {
        for px in 0..w {
            consume_conv3x3_border_rng(h, w, y, px, &mut ctx.rng);
        }
    }
    ctx.accf = row_max;
    Tensor {
        h: oh,
        w: ow,
        c: no,
        d: Data::F(out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn det_f32(seed: u64, n: usize) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(6364136223846793005).wrapping_add(1);
                ((s >> 40) as i32 - (1 << 23)) as f32 * (1.0 / (1 << 23) as f32)
            })
            .collect()
    }

    #[test]
    fn fc_batch_f32_matches_single_forward_bit_exact() {
        for &(ni, no, kind) in &[
            (24usize, 13usize, NT::Softmax),
            (32, 16, NT::Tanh),
            (17, 29, NT::Logistic),
        ] {
            let w_data = det_f32(0x1020_3040 ^ (no as u64), no * (ni + 1));
            let layer = Layer::FC {
                kind,
                ni,
                no,
                w: Weights::Float {
                    rows: no,
                    cols: ni + 1,
                    w: w_data,
                },
            };
            let prep = try_prepare(&layer).unwrap();
            // Mix empty, small, and chunk-crossing (> 96 timesteps) inputs.
            let shapes = [(1, 0), (1, 1), (1, 37), (2, 55), (1, 103)];
            let xs: Vec<Tensor> = shapes
                .iter()
                .enumerate()
                .map(|(idx, &(h, w))| Tensor {
                    h,
                    w,
                    c: ni,
                    d: Data::F(det_f32(0x8888 ^ (idx as u64 * 97 + no as u64), h * w * ni)),
                })
                .collect();
            let mut single_ctxs: Vec<Ctx> = (0..xs.len()).map(|_| Ctx::new(0)).collect();
            let want: Vec<Tensor> = xs
                .iter()
                .cloned()
                .zip(single_ctxs.iter_mut())
                .map(|(x, ctx)| forward(&prep, x, ctx))
                .collect();
            let mut batch_ctxs: Vec<Ctx> = (0..xs.len()).map(|_| Ctx::new(0)).collect();
            let got = forward_batch(&prep, xs, &mut batch_ctxs);
            assert_eq!(got.len(), want.len());
            for (i, (g, w)) in got.iter().zip(&want).enumerate() {
                assert_eq!((g.h, g.w, g.c), (w.h, w.w, w.c));
                assert_eq!(g.f().len(), w.f().len());
                for (j, (&gv, &wv)) in g.f().iter().zip(w.f()).enumerate() {
                    assert_eq!(
                        gv.to_bits(),
                        wv.to_bits(),
                        "fc_batch mismatch kind={kind:?} ni={ni} no={no} item={i} elem={j}: got={gv} want={wv}",
                    );
                }
            }
        }
    }
}
