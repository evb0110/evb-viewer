// Modified by EVB Viewer for in-memory page inference. See ../README.md.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccutil/tessdatamanager.cpp, src/lstm/network.cpp,
// src/lstm/lstmrecognizer.cpp, src/ccutil/unicharcompress.cpp and related files listed in NOTICE
//   (C) Copyright 2009, Google Inc.
//   (C) Copyright 2013, Google Inc.
//   (C) Copyright 2015, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! .traineddata container + Rust equivalent of LSTM network serialization (network.cpp CreateFromFile).
//! Returns `Err(String)` instead of panicking on corrupt/unsupported data.
use crate::reader::Reader;

/// legacy unicharset component (`TESSDATA_UNICHARSET`)
pub const TESSDATA_UNICHARSET: usize = 0;
pub const TESSDATA_LSTM: usize = 17;
pub const TESSDATA_LSTM_UNICHARSET: usize = 21;
pub const TESSDATA_LSTM_RECODER: usize = 22;
/// Number of TessdataTypes (TESSDATA_NUM_ENTRIES)
pub const TESSDATA_NUM_ENTRIES: usize = 24;
/// tessdatamanager.cpp kMaxNumTessdataEntries
const MAX_NUM_TESSDATA_ENTRIES: u32 = 1000;
/// Network nesting limit (to prevent stack overflow on a corrupt file)
const MAX_NET_DEPTH: usize = 64;
/// RecodedCharID kMaxCodeLen
const MAX_CODE_LEN: usize = 9;

/// TessdataManager::LoadMemBuffer. Components are read consecutively after the offset table as in
/// Tesseract; sizes are computed from offset differences. An empty component returns `None`
/// (IsComponentAvailable == false). The returned vector is always TESSDATA_NUM_ENTRIES long.
pub fn split_traineddata(data: &[u8]) -> Result<Vec<Option<&[u8]>>, String> {
    let mut r = Reader::new(data);
    let n = r.u32()?;
    if n > MAX_NUM_TESSDATA_ENTRIES {
        return Err("big-endian (or corrupt) traineddata not supported".into());
    }
    let n = n as usize;
    let mut offs = Vec::with_capacity(n);
    for _ in 0..n {
        offs.push(r.i64()?);
    }
    let size = data.len() as i64;
    let mut out = vec![None; TESSDATA_NUM_ENTRIES];
    for i in 0..n.min(TESSDATA_NUM_ENTRIES) {
        if offs[i] < 0 {
            continue;
        }
        if offs[i] > size {
            return Err(format!("component {i} offset outside file"));
        }
        let mut entry = size - offs[i];
        let mut j = i + 1;
        while j < n && offs[j] == -1 {
            j += 1;
        }
        if j < n {
            if offs[j] < 0 || offs[j] > size {
                return Err(format!("component {j} offset invalid"));
            }
            entry = offs[j] - offs[i];
        }
        if entry < 0 {
            return Err(format!("component {i} size negative"));
        }
        let bytes = r.take(entry as usize)?;
        if entry > 0 {
            out[i] = Some(bytes);
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i8)]
pub enum NT {
    None = 0,
    Input,
    Convolve,
    Maxpool,
    Parallel,
    Replicated,
    ParRlLstm,
    ParUdLstm,
    Par2dLstm,
    Series,
    Reconfig,
    XReversed,
    YReversed,
    XYTranspose,
    Lstm,
    LstmSummary,
    Logistic,
    PosClip,
    SymClip,
    Tanh,
    Relu,
    Linear,
    Softmax,
    SoftmaxNoCtc,
    LstmSoftmax,
    LstmSoftmaxEncoded,
    TensorFlow,
}
const ALL_NT: [NT; 27] = [
    NT::None,
    NT::Input,
    NT::Convolve,
    NT::Maxpool,
    NT::Parallel,
    NT::Replicated,
    NT::ParRlLstm,
    NT::ParUdLstm,
    NT::Par2dLstm,
    NT::Series,
    NT::Reconfig,
    NT::XReversed,
    NT::YReversed,
    NT::XYTranspose,
    NT::Lstm,
    NT::LstmSummary,
    NT::Logistic,
    NT::PosClip,
    NT::SymClip,
    NT::Tanh,
    NT::Relu,
    NT::Linear,
    NT::Softmax,
    NT::SoftmaxNoCtc,
    NT::LstmSoftmax,
    NT::LstmSoftmaxEncoded,
    NT::TensorFlow,
];
const TYPE_NAMES: [&str; 27] = [
    "Invalid",
    "Input",
    "Convolve",
    "Maxpool",
    "Parallel",
    "Replicated",
    "ParBidiLSTM",
    "DepParUDLSTM",
    "Par2dLSTM",
    "Series",
    "Reconfig",
    "RTLReversed",
    "TTBReversed",
    "XYTranspose",
    "LSTM",
    "SummLSTM",
    "Logistic",
    "LinLogistic",
    "LinTanh",
    "Tanh",
    "Relu",
    "Linear",
    "Softmax",
    "SoftmaxNoCTC",
    "LSTMSoftmax",
    "LSTMBinarySoftmax",
    "TensorFlow",
];
fn nt_from(i: i8) -> Result<NT, String> {
    ALL_NT
        .get(i as usize)
        .filter(|_| i >= 0)
        .copied()
        .ok_or_else(|| format!("invalid layer type {i}"))
}

/// i32 size field: error if negative (Tesseract's `ni < 0 || no < 0` rejection).
fn dim(v: i32, what: &str) -> Result<usize, String> {
    if v < 0 {
        Err(format!("negative {what}: {v}"))
    } else {
        Ok(v as usize)
    }
}

/// Before reading, verifies that `n` elements (each `elem` bytes) remain in the buffer
/// (prevents huge allocations on a corrupt file).
fn check_avail(r: &Reader, n: usize, elem: usize) -> Result<(), String> {
    let need = n.checked_mul(elem).ok_or("size overflow")?;
    if need > r.buf.len() - r.pos {
        return Err(format!(
            "EOF: {need} bytes needed, {} remaining",
            r.buf.len() - r.pos
        ));
    }
    Ok(())
}

/// WeightMatrix: int8 (per-row scale) or float. The last column is the bias.
pub enum Weights {
    Int {
        rows: usize,
        cols: usize,
        w: Vec<i8>,
        scales: Vec<f32>,
    },
    Float {
        rows: usize,
        cols: usize,
        w: Vec<f32>,
    },
}
impl Weights {
    pub fn rows(&self) -> usize {
        match self {
            Weights::Int { rows, .. } | Weights::Float { rows, .. } => *rows,
        }
    }
    pub fn cols(&self) -> usize {
        match self {
            Weights::Int { cols, .. } | Weights::Float { cols, .. } => *cols,
        }
    }
    pub fn is_int(&self) -> bool {
        matches!(self, Weights::Int { .. })
    }
    /// GENERIC_2D_ARRAY<double>::DeSerialize (FAST_FLOAT: double -> float)
    fn read_f64_array(r: &mut Reader) -> Result<(usize, usize, Vec<f32>), String> {
        let d1 = dim(r.i32()?, "dim1")?;
        let d2 = dim(r.i32()?, "dim2")?;
        let _empty = r.f64()?;
        let n = d1.checked_mul(d2).ok_or("size overflow")?;
        check_avail(r, n, 8)?;
        let mut w = Vec::with_capacity(n);
        for _ in 0..n {
            w.push(r.f64()? as f32);
        }
        Ok((d1, d2, w))
    }
    /// WeightMatrix::DeSerialize. `training`: if the layer was saved in training mode, after the float
    /// weights come updates_ (and dw_sq_sum_ for Adam); they are read and discarded.
    fn read(r: &mut Reader, training: bool) -> Result<Self, String> {
        let mode = r.u8()?;
        const INT8: u8 = 1;
        const ADAM: u8 = 4;
        const DOUBLE: u8 = 128;
        if mode & DOUBLE == 0 {
            if training || mode & INT8 != 0 {
                return Err(MSG_OLD_WEIGHTS.into());
            }
            let rows = dim(r.i32()?, "rows")?;
            let cols = dim(r.i32()?, "cols")?;
            let _empty = r.f32()?;
            let n = rows.checked_mul(cols).ok_or("size overflow")?;
            check_avail(r, n, 4)?;
            let mut w = Vec::with_capacity(n);
            for _ in 0..n {
                w.push(r.f32()?);
            }
            return Ok(Weights::Float { rows, cols, w });
        }
        if mode & INT8 != 0 {
            let d1 = dim(r.i32()?, "dim1")?;
            let d2 = dim(r.i32()?, "dim2")?;
            let _empty = r.i8()?;
            let n = d1.checked_mul(d2).ok_or("size overflow")?;
            let w: Vec<i8> = r.take(n)?.iter().map(|&b| b as i8).collect();
            let ns = r.u32()?;
            if ns > 100_000_000 {
                return Err("scale vector too large".into());
            }
            check_avail(r, ns as usize, 8)?;
            let mut scales = Vec::with_capacity(ns as usize);
            for _ in 0..ns {
                scales.push((r.f64()? / 127.0) as f32);
            }
            if scales.len() < d1 {
                return Err(format!("scale count {} < row count {d1}", scales.len()));
            }
            Ok(Weights::Int {
                rows: d1,
                cols: d2,
                w,
                scales,
            })
        } else {
            let (d1, d2, w) = Self::read_f64_array(r)?;
            if training {
                Self::read_f64_array(r)?; // updates_
                if mode & ADAM != 0 {
                    Self::read_f64_array(r)?; // dw_sq_sum_
                }
            }
            Ok(Weights::Float {
                rows: d1,
                cols: d2,
                w,
            })
        }
    }
}

pub enum Layer {
    /// `ni` = Tesseract Input::ni_ (height; depth if height is 1), `no` = depth.
    Input {
        ni: usize,
        no: usize,
        height: i32,
        width: i32,
        depth: i32,
    },
    Series(Vec<Layer>),
    Parallel {
        kind: NT,
        subs: Vec<Layer>,
    },
    Reversed {
        kind: NT,
        sub: Box<Layer>,
    },
    Convolve {
        ni: usize,
        hx: usize,
        hy: usize,
    },
    Maxpool {
        ni: usize,
        sx: usize,
        sy: usize,
    },
    Reconfig {
        ni: usize,
        sx: usize,
        sy: usize,
    },
    FC {
        kind: NT,
        ni: usize,
        no: usize,
        w: Weights,
    },
    /// `nf`: width of the softmax feedback (LSTMSoftmax: no, Encoded: ceil_log2(no), others: 0).
    /// `gates`: CI, GI, GF1, GO (+ GFS if 2D); each is ns x (na+1).
    Lstm {
        kind: NT,
        ni: usize,
        ns: usize,
        no: usize,
        nf: usize,
        is_2d: bool,
        gates: Vec<Weights>,
        softmax: Option<Box<Layer>>,
    },
}

/// lstm.cpp ceil_log2
fn ceil_log2(n: usize) -> usize {
    if n <= 1 {
        0
    } else {
        (usize::BITS - (n - 1).leading_zeros()) as usize
    }
}

impl Layer {
    pub fn no(&self) -> usize {
        match self {
            Layer::Input { no, .. } => *no,
            Layer::Series(v) => v.last().map_or(0, |l| l.no()),
            Layer::Parallel { subs, .. } => subs.iter().map(|s| s.no()).sum(),
            Layer::Reversed { sub, .. } => sub.no(),
            Layer::Convolve { ni, hx, hy } => ni * (2 * hx + 1) * (2 * hy + 1),
            Layer::Maxpool { ni, .. } => *ni,
            Layer::Reconfig { ni, sx, sy } => ni * sx * sy,
            Layer::FC { no, .. } => *no,
            Layer::Lstm { no, .. } => *no,
        }
    }
    /// Releases the weight values (the shapes stay): used once the weights have been packed for the forward
    /// pass ([`crate::forward::Prep`]) so they are not kept twice.
    pub fn release_weights(&mut self) {
        fn rel(w: &mut Weights) {
            match w {
                Weights::Int { w, scales, .. } => {
                    *w = Vec::new();
                    *scales = Vec::new();
                }
                Weights::Float { w, .. } => *w = Vec::new(),
            }
        }
        match self {
            Layer::Series(v) => v.iter_mut().for_each(Layer::release_weights),
            Layer::Parallel { subs, .. } => subs.iter_mut().for_each(Layer::release_weights),
            Layer::Reversed { sub, .. } => sub.release_weights(),
            Layer::FC { w, .. } => rel(w),
            Layer::Lstm { gates, softmax, .. } => {
                gates.iter_mut().for_each(rel);
                if let Some(s) = softmax {
                    s.release_weights();
                }
            }
            Layer::Input { .. }
            | Layer::Convolve { .. }
            | Layer::Maxpool { .. }
            | Layer::Reconfig { .. } => {}
        }
    }

    pub fn describe(&self, depth: usize, out: &mut String) {
        let pad = "  ".repeat(depth);
        match self {
            Layer::Series(v) => {
                out.push_str(&format!("{pad}Series\n"));
                v.iter().for_each(|l| l.describe(depth + 1, out));
            }
            Layer::Parallel { kind, subs } => {
                out.push_str(&format!("{pad}{kind:?}\n"));
                subs.iter().for_each(|l| l.describe(depth + 1, out));
            }
            Layer::Reversed { kind, sub } => {
                out.push_str(&format!("{pad}{kind:?}\n"));
                sub.describe(depth + 1, out);
            }
            Layer::FC { kind, ni, no, w } => out.push_str(&format!(
                "{pad}FC {kind:?} {ni}->{no} ({})\n",
                if w.is_int() { "int8" } else { "f32" }
            )),
            Layer::Lstm {
                kind,
                ni,
                ns,
                no,
                is_2d,
                softmax,
                ..
            } => {
                out.push_str(&format!(
                    "{pad}{kind:?} ni={ni} ns={ns} no={no}{}\n",
                    if *is_2d { " 2D" } else { "" }
                ));
                if let Some(s) = softmax {
                    s.describe(depth + 1, out);
                }
            }
            Layer::Input {
                height,
                width,
                depth: d,
                ..
            } => out.push_str(&format!("{pad}Input h={height} w={width} d={d}\n")),
            Layer::Convolve { ni, hx, hy } => out.push_str(&format!(
                "{pad}Convolve ni={ni} {}x{}\n",
                2 * hx + 1,
                2 * hy + 1
            )),
            Layer::Maxpool { sx, sy, .. } => out.push_str(&format!("{pad}Maxpool {sx}x{sy}\n")),
            Layer::Reconfig { sx, sy, .. } => out.push_str(&format!("{pad}Reconfig {sx}x{sy}\n")),
        }
    }
}

/// Network::CreateFromFile
pub fn read_network(r: &mut Reader) -> Result<Layer, String> {
    read_network_d(r, 0)
}

fn read_network_d(r: &mut Reader, depth: usize) -> Result<Layer, String> {
    if depth > MAX_NET_DEPTH {
        return Err("network nesting too deep".into());
    }
    let mut t = r.i8()?;
    if t == 0 {
        let name = r.string()?;
        t = TYPE_NAMES
            .iter()
            .position(|n| *n == name)
            .ok_or(format!("unknown layer {name}"))? as i8;
    }
    let kind = nt_from(t)?;
    let training = r.i8()? == 1; // TS_ENABLED
    let _backprop = r.i8()?;
    let flags = r.i32()?;
    let ni = dim(r.i32()?, "ni")?;
    let no = dim(r.i32()?, "no")?;
    let _nw = dim(r.i32()?, "num_weights")?;
    let _name = r.string()?;
    use NT::*;
    let layer = match kind {
        Input => {
            // StaticShape::DeSerialize
            let _batch = r.i32()?;
            let height = r.i32()?;
            let width = r.i32()?;
            let depth = r.i32()?;
            let _loss = r.i32()?;
            // Reasonable limits: prevents huge image/tensor allocations on a corrupt file
            if height < 0
                || width < 0
                || depth <= 0
                || height > 4096
                || width > 1 << 20
                || depth > 4096
            {
                return Err(format!(
                    "invalid input shape h={height} w={width} d={depth}"
                ));
            }
            Layer::Input {
                ni,
                no,
                height,
                width,
                depth,
            }
        }
        Convolve => {
            let hx = r.i32()?;
            let hy = r.i32()?;
            if hx < 0 || hy < 0 || ni == 0 {
                return Err(format!("invalid Convolve ni={ni} hx={hx} hy={hy}"));
            }
            let (hx, hy) = (hx as usize, hy as usize);
            ni.checked_mul(2 * hx + 1)
                .and_then(|v| v.checked_mul(2 * hy + 1))
                .filter(|&v| v <= i32::MAX as usize)
                .ok_or("Convolve output overflow")?;
            Layer::Convolve { ni, hx, hy }
        }
        Maxpool | Reconfig => {
            let sx = r.i32()?;
            let sy = r.i32()?;
            if sx <= 0 || sy <= 0 || ni == 0 {
                return Err(format!("invalid {kind:?} ni={ni} sx={sx} sy={sy}"));
            }
            let (sx, sy) = (sx as usize, sy as usize);
            ni.checked_mul(sx)
                .and_then(|v| v.checked_mul(sy))
                .filter(|&v| v <= i32::MAX as usize)
                .ok_or("Reconfig output overflow")?;
            if kind == Maxpool {
                Layer::Maxpool { ni, sx, sy }
            } else {
                Layer::Reconfig { ni, sx, sy }
            }
        }
        Series | Parallel | Replicated | ParRlLstm | ParUdLstm | Par2dLstm | XReversed
        | YReversed | XYTranspose => {
            let n = r.u32()?;
            if n > 10000 {
                return Err("too many sub-networks".into());
            }
            // Plumbing::DeSerialize (5.5.4): an empty stack, or a Series of a single network, is rejected
            if n == 0 || (kind == Series && n == 1) {
                return Err(format!("{kind:?} with {n} sub-network(s)"));
            }
            let mut subs = Vec::new();
            for _ in 0..n {
                subs.push(read_network_d(r, depth + 1)?);
            }
            const NF_LAYER_SPECIFIC_LR: i32 = 64;
            if flags & NF_LAYER_SPECIFIC_LR != 0 {
                let m = r.u32()? as usize;
                r.take(m.checked_mul(4).ok_or("size overflow")?)?; // learning_rates_ (float)
            }
            if subs.is_empty() {
                return Err(format!("{kind:?} empty"));
            }
            match kind {
                Series => Layer::Series(subs),
                XReversed | YReversed | XYTranspose => {
                    if subs.len() != 1 {
                        return Err(format!(
                            "{kind:?} expects a single sub-network, {} present",
                            subs.len()
                        ));
                    }
                    Layer::Reversed {
                        kind,
                        sub: Box::new(subs.pop().unwrap()),
                    }
                }
                _ => Layer::Parallel { kind, subs },
            }
        }
        Lstm | LstmSummary | LstmSoftmax | LstmSoftmaxEncoded => {
            let na = dim(r.i32()?, "na")?;
            let nf = match kind {
                LstmSoftmax => no,
                LstmSoftmaxEncoded => {
                    if no == 0 {
                        return Err("LSTMBinarySoftmax no=0".into());
                    }
                    ceil_log2(no)
                }
                _ => 0,
            };
            let mut gates = Vec::new();
            let mut is_2d = false;
            for w in 0..5 {
                if w == 4 && !is_2d {
                    continue;
                }
                gates.push(Weights::read(r, training)?);
                if w == 0 {
                    let ns = gates[0].rows();
                    is_2d = na.checked_sub(nf) == ni.checked_add(2 * ns);
                }
            }
            let ns = gates[0].rows();
            let want_na = ni + nf + ns + if is_2d { ns } else { 0 };
            if na != want_na {
                return Err(format!(
                    "LSTM na={na} expected {want_na} (ni={ni} nf={nf} ns={ns})"
                ));
            }
            for g in &gates {
                if g.rows() != ns || g.cols() != na + 1 || g.is_int() != gates[0].is_int() {
                    return Err(format!(
                        "LSTM gate size {}x{} (expected {ns}x{})",
                        g.rows(),
                        g.cols(),
                        na + 1
                    ));
                }
            }
            if ns == 0 {
                return Err("LSTM ns=0".into());
            }
            let softmax = if matches!(kind, LstmSoftmax | LstmSoftmaxEncoded) {
                let s = read_network_d(r, depth + 1)?;
                match &s {
                    Layer::FC {
                        ni: sni,
                        no: sno,
                        w,
                        ..
                    } if *sni == ns && *sno == no && w.is_int() == gates[0].is_int() => {}
                    _ => return Err("LSTM softmax sub-layer incompatible".into()),
                }
                Some(Box::new(s))
            } else {
                if no != ns {
                    return Err(format!("LSTM no={no} != ns={ns}"));
                }
                Option::None
            };
            Layer::Lstm {
                kind,
                ni,
                ns,
                no,
                nf,
                is_2d,
                gates,
                softmax,
            }
        }
        Logistic | PosClip | SymClip | Tanh | Relu | Linear | Softmax | SoftmaxNoCtc => {
            let w = Weights::read(r, training)?;
            if w.rows() != no || w.cols() != ni + 1 {
                return Err(format!(
                    "FC weight size {}x{} (expected {no}x{})",
                    w.rows(),
                    w.cols(),
                    ni + 1
                ));
            }
            Layer::FC { kind, ni, no, w }
        }
        _ => return Err(format!("unsupported layer {kind:?}")),
    };
    Ok(layer)
}

/// The part of UNICHARSET that is needed: strings, property bits, script.
pub struct Unicharset {
    pub s: Vec<String>,
    props: Vec<u32>,
    script: Vec<String>,
}

/// TFile::FGets(buffer, 256): reads at most 255 bytes or up to and including the end of line.
fn fgets<'a>(r: &mut Reader<'a>) -> Option<&'a [u8]> {
    let start = r.pos;
    let mut size = 0;
    while size + 1 < 256 && r.pos < r.buf.len() {
        let c = r.buf[r.pos];
        r.pos += 1;
        size += 1;
        if c == b'\n' {
            break;
        }
    }
    if size > 0 {
        Some(&r.buf[start..r.pos])
    } else {
        None
    }
}

impl Unicharset {
    pub fn parse(text: &str) -> Result<Unicharset, String> {
        Self::load(&mut Reader::new(text.as_bytes()))
    }
    /// UNICHARSET::load_via_fgets (via TFile; for an embedded unicharset the read position
    /// stays right after the last line).
    pub fn load(r: &mut Reader) -> Result<Unicharset, String> {
        let first = fgets(r).ok_or("unicharset empty")?;
        let first = String::from_utf8_lossy(first);
        let n: usize = first
            .split_ascii_whitespace()
            .next()
            .and_then(|t| t.parse().ok())
            .ok_or("unicharset size could not be read")?;
        let cap = n.min(r.buf.len() - r.pos);
        let (mut s, mut props, mut script) = (
            Vec::with_capacity(cap),
            Vec::with_capacity(cap),
            Vec::with_capacity(cap),
        );
        for id in 0..n {
            let l = fgets(r).ok_or("unicharset truncated")?;
            let l = String::from_utf8_lossy(l);
            let mut t: Vec<&str> = l.split_ascii_whitespace().collect();
            let uni = *t
                .first()
                .ok_or_else(|| format!("unicharset line {id} empty"))?;
            // `stream >> std::hex >> properties`: reads the hex prefix of the token; the rest of the token
            // (garbage after the number) is what the next extraction reads
            let (p, used) = t
                .get(1)
                .and_then(|p| crate::unichar::istream_hex_prefix(p.as_bytes()))
                .ok_or_else(|| format!("unicharset line {id}: property could not be read"))?;
            if used < t[1].len() {
                let rest = &t[1][used..];
                t.insert(2, rest);
            }
            s.push(if uni == "NULL" {
                " ".to_string()
            } else {
                uni.to_string()
            });
            props.push(p);
            let numeric = |f: &str| {
                f.contains(',')
                    && f.bytes()
                        .next()
                        .is_some_and(|b| b.is_ascii_digit() || b == b'-' || b == b'+')
            };
            let sc = if t.len() > 2 && numeric(t[2]) {
                t.get(3)
            } else {
                t.get(2)
            };
            script.push(sc.unwrap_or(&"NULL").to_string());
        }
        Ok(Unicharset { s, props, script })
    }
    pub fn len(&self) -> usize {
        self.s.len()
    }
    pub fn is_empty(&self) -> bool {
        self.s.is_empty()
    }
    /// script names per unichar (for OSD `AddAllScriptsConverted`; may contain duplicates)
    pub fn scripts(&self) -> impl Iterator<Item = &str> {
        self.script.iter().map(|s| s.as_str())
    }
    pub fn is_digit(&self, id: i32) -> bool {
        id >= 0 && self.props.get(id as usize).is_some_and(|p| p & 8 != 0)
    }
    pub fn is_space_delimited(&self, id: i32) -> bool {
        if id < 0 {
            return true;
        }
        !matches!(
            self.script.get(id as usize).map(|s| s.as_str()),
            Some("Han" | "Thai" | "Hangul" | "Hiragana" | "Katakana")
        )
    }
    /// Dict::IsSpaceDelimitedLang
    pub fn space_delimited_lang(&self) -> bool {
        !self
            .script
            .iter()
            .any(|s| matches!(s.as_str(), "Han" | "Katakana" | "Thai"))
    }
    /// UNICHARSET::has_special_codes
    pub(crate) fn has_special_codes(&self) -> bool {
        self.s.get(2).is_some_and(|s| s == "|Broken|0|1")
    }
}

/// `UNICHARSET::load_via_fgets` checks added in Tesseract 5.5.4 (size range, duplicate or empty
/// representations), with Tesseract's own error messages. The insertion rules are those of
/// [`crate::unichar::UnicharsetExt::parse`].
fn check_unicharset(text: &[u8]) -> Result<(), String> {
    crate::unichar::UnicharsetExt::parse(text).map(|_| ())
}

/// Message of `WeightMatrix::DeSerializeOld` (FAST_FLOAT build, 5.5.4)
const MSG_OLD_WEIGHTS: &str = "Error: old format weight matrix not supported, cannot load model";
/// Message of `LSTMRecognizer::LoadRecoder`
const MSG_SPACE_GARBLED: &str = "Space was garbled in recoding!!";

/// If `err` (a [`Model::from_bytes`] error) is a condition for which Tesseract 5.5.4 writes its own
/// message while loading the LSTM model, that message (one stderr line). Tesseract then writes
/// `Error: Failed to load the LSTM model from <path>` and `Failed loading language '<lang>'`.
pub fn tesseract_load_message(err: &str) -> Option<&str> {
    const PREFIXES: [&str; 4] = [
        "Error: null_char ",
        "Error: recoder code range ",
        "Error: unicharset has ",
        crate::unichar::DUP_UNICHAR_MSG_PREFIX,
    ];
    if err == MSG_OLD_WEIGHTS
        || err == MSG_SPACE_GARBLED
        || PREFIXES.iter().any(|p| err.starts_with(p))
    {
        Some(err)
    } else {
        None
    }
}

/// UnicharCompress::DeSerialize (encoder_ vector)
fn read_recoder(r: &mut Reader) -> Result<Vec<Vec<i32>>, String> {
    let m = r.u32()? as usize;
    check_avail(r, m, 5)?;
    let mut encoder = Vec::with_capacity(m);
    for _ in 0..m {
        let _selfnorm = r.i8()?;
        let len = r.u32()? as usize;
        if len > MAX_CODE_LEN {
            return Err(format!("recoder code length {len} > {MAX_CODE_LEN}"));
        }
        let mut code = Vec::with_capacity(len);
        for _ in 0..len {
            let c = r.i32()?;
            // RecodedCharID::DeSerialize (5.5.4): codes outside [0, UINT16_MAX) are rejected
            if !(0..u16::MAX as i32).contains(&c) {
                return Err(format!("recoder code {c} out of range"));
            }
            code.push(c);
        }
        encoder.push(code);
    }
    Ok(encoder)
}

/// LSTMRecognizer training_flags_ bits
const TF_INT_MODE: i32 = 1;
const TF_COMPRESS_UNICHARSET: i32 = 64;

pub struct Model {
    pub net: Layer,
    pub spec: String,
    pub null_char: i32,
    pub sample_iteration: i32,
    pub training_flags: i32,
    pub unicharset: Unicharset,
    pub dict: Option<crate::dict::Dict>,
    /// true if the output loss is LT_SOFTMAX (SoftmaxNoCTC) (SimpleTextOutput)
    pub simple_text: bool,
    /// unichar id -> code sequence (UnicharCompress encoder_)
    pub encoder: Vec<Vec<i32>>,
    /// LSTMRecognizer::IsIntMode (training_flags_ & TF_INT_MODE)
    pub int_mode: bool,
    /// Messages Tesseract writes during Dict::LoadLSTM (corrupt dawg skipped, etc.)
    pub dict_warnings: Vec<String>,
}

impl Model {
    pub fn load(path: &str) -> Result<Model, String> {
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        Self::from_bytes(&data)
    }

    /// LSTMRecognizer::Load + DeSerialize. If unicharset/recoder are absent as separate components
    /// (old format, `include_charsets`) they are read from inside the LSTM block.
    pub fn from_bytes(data: &[u8]) -> Result<Model, String> {
        let comps = split_traineddata(data)?;
        let lstm = comps[TESSDATA_LSTM].ok_or("LSTM component missing")?;
        let mut r = Reader::new(lstm);
        let net = read_network(&mut r)?;
        let include_charsets =
            comps[TESSDATA_LSTM_UNICHARSET].is_none() || comps[TESSDATA_LSTM_RECODER].is_none();
        let embedded_us = if include_charsets {
            let start = r.pos;
            let us = Unicharset::load(&mut r);
            check_unicharset(&lstm[start..r.pos])?;
            Some(us?)
        } else {
            None
        };
        let spec = r.string()?;
        let training_flags = r.i32()?;
        let _training_iteration = r.i32()?;
        let sample_iteration = r.i32()?;
        let null_char = r.i32()?;
        // LSTMRecognizer::DeSerialize (5.5.4): null_char indexes the softmax output
        let num_outputs = net.no();
        if null_char < 0 || null_char as usize >= num_outputs {
            return Err(format!(
                "Error: null_char {null_char} out of range for network with {num_outputs} outputs"
            ));
        }
        let _adam_beta = r.f32()?;
        let _learning_rate = r.f32()?;
        let _momentum = r.f32()?;
        let recoding = training_flags & TF_COMPRESS_UNICHARSET != 0;
        let (unicharset, rec_bytes): (Unicharset, Option<&[u8]>) = match embedded_us {
            Some(us) => (us, None),
            None => {
                let us = comps[TESSDATA_LSTM_UNICHARSET].unwrap_or_default();
                check_unicharset(us)?;
                (
                    Unicharset::load(&mut Reader::new(us))?,
                    comps[TESSDATA_LSTM_RECODER],
                )
            }
        };
        // LSTMRecognizer::LoadRecoder
        let encoder = if recoding {
            match rec_bytes {
                Some(b) => read_recoder(&mut Reader::new(b))?,
                None => read_recoder(&mut r)?,
            }
        } else {
            // UnicharCompress::SetupPassThrough: each unichar maps to its own code.
            // NOTE: if there are no special codes, Tesseract adds an extra code mapped to size; since that
            // code does not decode to a valid unichar id, it is not added here.
            let _ = unicharset.has_special_codes();
            (0..unicharset.len() as i32).map(|u| vec![u]).collect()
        };
        // With recoding, space must map to code 0 (LSTMRecognizer::LoadRecoder)
        if recoding && encoder.first().is_none_or(|c| c.first() != Some(&0)) {
            return Err(MSG_SPACE_GARBLED.into());
        }
        // LSTMRecognizer::Load (5.5.4): the recoder's code range (max code + 1; pass-through: one code per
        // unichar, plus one if the unicharset has no special codes) must fit the network output
        let code_range = if recoding {
            encoder
                .iter()
                .flatten()
                .map(|&c| c + 1)
                .max()
                .unwrap_or(0)
                .max(0) as usize
        } else {
            unicharset.len() + usize::from(!unicharset.has_special_codes())
        };
        if num_outputs > 0 && code_range > num_outputs {
            return Err(format!(
                "Error: recoder code range {code_range} exceeds network output count {num_outputs}"
            ));
        }
        let int_mode = training_flags & TF_INT_MODE != 0;
        let (dict, dict_warnings) = crate::dict::Dict::load_logged(&comps, &unicharset);
        let simple_text = output_kind(&net) == Some(NT::SoftmaxNoCtc);
        let m = Model {
            net,
            spec,
            null_char,
            sample_iteration,
            training_flags,
            unicharset,
            dict,
            simple_text,
            encoder,
            int_mode,
            dict_warnings,
        };
        m.validate()?;
        Ok(m)
    }

    /// Structural consistency: layer depths chain, int/float mode is compatible, codes are within
    /// the output range. If successful, `forward::prepare` and forward do not panic.
    fn validate(&self) -> Result<(), String> {
        let first = first_layer(&self.net);
        let depth = match first {
            Layer::Input { depth, .. } => *depth as usize,
            _ => return Err("network does not start with an Input layer".into()),
        };
        let (out_c, _) = check_shape(&self.net, depth, self.int_mode, true)?;
        if out_c == 0 {
            return Err("network output empty".into());
        }
        if self.null_char < 0 || self.null_char as usize >= out_c {
            return Err(format!(
                "null_char {} outside output range ({out_c})",
                self.null_char
            ));
        }
        if self.encoder.len() > self.unicharset.len() {
            return Err(format!(
                "recoder {} unichars, unicharset {}",
                self.encoder.len(),
                self.unicharset.len()
            ));
        }
        for c in self.encoder.iter().flatten() {
            if *c < 0 || *c as usize >= out_c {
                return Err(format!("recoder code {c} outside output range ({out_c})"));
            }
        }
        Ok(())
    }
}

fn first_layer(l: &Layer) -> &Layer {
    match l {
        Layer::Series(v) => first_layer(&v[0]),
        _ => l,
    }
}

/// Depth (channel) inference. `int`: whether the input is int8. Returns: (output channel, whether the output is int).
/// `top`: outermost Series (its first layer must be Input).
fn check_shape(l: &Layer, c: usize, int: bool, top: bool) -> Result<(usize, bool), String> {
    /// Per-layer channel limit (prevents huge tensor allocations on a corrupt file)
    const MAX_DEPTH: usize = 1 << 20;
    /// The same for a convolution window: its output is allocated for every position of the line. The models in use
    /// have 3x3 windows over 1 to 3 channels.
    const MAX_CONVOLVE_DEPTH: usize = 1 << 14;
    let r = check_shape_inner(l, c, int, top)?;
    if r.0 == 0 {
        return Err("layer without output".into());
    }
    if r.0 > MAX_DEPTH || matches!(l, Layer::Convolve { .. }) && r.0 > MAX_CONVOLVE_DEPTH {
        return Err(format!("layer depth too large: {}", r.0));
    }
    Ok(r)
}

fn check_shape_inner(l: &Layer, c: usize, int: bool, top: bool) -> Result<(usize, bool), String> {
    let wmode = |w: &Weights, int: bool| -> Result<(), String> {
        if w.is_int() != int {
            Err(format!(
                "weight mode ({}) incompatible with input mode ({})",
                if w.is_int() { "int" } else { "float" },
                if int { "int" } else { "float" }
            ))
        } else {
            Ok(())
        }
    };
    let need = |ni: usize, what: &str| -> Result<(), String> {
        if ni != c {
            Err(format!("{what}: ni={ni} but incoming depth {c}"))
        } else {
            Ok(())
        }
    };
    Ok(match l {
        Layer::Input { .. } => {
            if !top {
                return Err("Input must be at the start of the network".into());
            }
            (c, int)
        }
        Layer::Series(v) => {
            let (mut c, mut int) = (c, int);
            for (i, s) in v.iter().enumerate() {
                (c, int) = check_shape(s, c, int, top && i == 0)?;
            }
            (c, int)
        }
        Layer::Parallel { subs, .. } => {
            let mut total = 0;
            let mut mode = None;
            for s in subs {
                let (sc, si) = check_shape(s, c, int, false)?;
                if *mode.get_or_insert(si) != si {
                    return Err("Parallel sub-networks have different int/float modes".into());
                }
                total += sc;
            }
            (total, mode.unwrap_or(int))
        }
        Layer::Reversed { sub, .. } => check_shape(sub, c, int, false)?,
        Layer::Convolve { ni, .. } => {
            need(*ni, "Convolve")?;
            (l.no(), int)
        }
        Layer::Maxpool { ni, .. } => {
            need(*ni, "Maxpool")?;
            (*ni, int)
        }
        Layer::Reconfig { ni, .. } => {
            need(*ni, "Reconfig")?;
            (l.no(), int)
        }
        Layer::FC { kind, ni, no, w } => {
            need(*ni, "FC")?;
            wmode(w, int)?;
            if !matches!(
                kind,
                NT::Logistic
                    | NT::PosClip
                    | NT::SymClip
                    | NT::Tanh
                    | NT::Relu
                    | NT::Linear
                    | NT::Softmax
                    | NT::SoftmaxNoCtc
            ) {
                return Err(format!("FC type {kind:?}"));
            }
            // FullyConnected::Forward: only the NT_SOFTMAX output is always float
            (*no, int && *kind != NT::Softmax)
        }
        Layer::Lstm {
            ni,
            no,
            gates,
            softmax,
            ..
        } => {
            need(*ni, "LSTM")?;
            wmode(&gates[0], int)?;
            if let Some(s) = softmax {
                if let Layer::FC { w, .. } = &**s {
                    wmode(w, int)?;
                }
                (*no, false)
            } else {
                (*no, int)
            }
        }
    })
}

/// Type of the last FC that determines the network output loss (Network::OutputShape loss_type).
fn output_kind(l: &Layer) -> Option<NT> {
    match l {
        Layer::FC { kind, .. } => Some(*kind),
        Layer::Series(v) => v.last().and_then(output_kind),
        Layer::Parallel { subs, .. } => subs.first().and_then(output_kind),
        Layer::Reversed { sub, .. } => output_kind(sub),
        Layer::Lstm {
            softmax: Some(s), ..
        } => output_kind(s),
        _ => None,
    }
}

impl Model {
    /// Network::NumInputs == Input::ni_: input height (depth if height is 1);
    /// 0 = variable height (ImageData::PreScale target becomes min(h, 48)).
    pub fn input_height(&self) -> usize {
        match first_layer(&self.net) {
            Layer::Input { height, depth, .. } => {
                if *height == 1 {
                    *depth as usize
                } else {
                    *height as usize
                }
            }
            _ => 36,
        }
    }
    /// Network::InputShape (height, width, depth) — StaticShape values.
    pub fn input_shape(&self) -> (usize, usize, usize) {
        match first_layer(&self.net) {
            Layer::Input {
                height,
                width,
                depth,
                ..
            } => (*height as usize, *width as usize, *depth as usize),
            _ => (36, 0, 1),
        }
    }
    /// Network::XScaleFactor (product of maxpool/reconfig x scales)
    pub fn x_scale_factor(&self) -> usize {
        fn f(l: &Layer) -> usize {
            match l {
                Layer::Series(v) => v.iter().map(f).fold(1usize, |a, b| a.saturating_mul(b)),
                // Plumbing::XScaleFactor: that of the first subnetwork (including XYTranspose)
                Layer::Parallel { subs, .. } => subs.first().map_or(1, f),
                Layer::Reversed { sub, .. } => f(sub),
                Layer::Maxpool { sx, .. } | Layer::Reconfig { sx, .. } => *sx,
                _ => 1,
            }
        }
        f(&self.net)
    }
}
