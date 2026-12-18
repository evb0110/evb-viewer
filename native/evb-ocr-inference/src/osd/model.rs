// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/classify/intproto.cpp, src/classify/cutoffs.cpp,
// src/classify/clusttool.cpp
//   (c) Copyright Hewlett-Packard Company, 1988.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! `osd.traineddata` (legacy static classifier) loader: unicharset (script table, fragments),
//! inttemp (`Classify::ReadIntTemplates`, version >= 2; fontinfo + fontset tables), pffmtable
//! (`Classify::ReadNewCutoffs`) and normproto (`Classify::ReadNormProtos`, clusttool.cpp
//! `ReadParamDesc`/`ReadPrototype`). Only the fields used by OSD are kept. Models with a `shapetable`
//! component (non-flat shape table) are not supported: osd.traineddata has none.
use crate::unichar::UnicharsetExt;

/// intproto.h constants
pub const NUM_CP_BUCKETS: usize = 24;
pub const WERDS_PER_CP_VECTOR: usize = 2;
pub const CP_WORDS: usize = NUM_CP_BUCKETS * NUM_CP_BUCKETS * NUM_CP_BUCKETS * WERDS_PER_CP_VECTOR;
pub const PROTOS_PER_PROTO_SET: usize = 64;
pub const NUM_PP_PARAMS: usize = 3;
pub const NUM_PP_BUCKETS: usize = 64;
pub const WERDS_PER_PP_VECTOR: usize = 2;
pub const PP_WORDS: usize = NUM_PP_PARAMS * NUM_PP_BUCKETS * WERDS_PER_PP_VECTOR;
pub const MAX_NUM_CONFIGS: usize = 64;
pub const MAX_NUM_PROTOS: usize = 512;
/// matchdefs.h MAX_NUM_CLASSES (INT16_MAX)
pub const MAX_NUM_CLASSES: usize = i16::MAX as usize;
/// cutoffs.cpp MAX_CUTOFF
const MAX_CUTOFF: u16 = 1000;
/// intproto.h MAX_NUM_CLASS_PRUNERS
const MAX_NUM_CLASS_PRUNERS: usize = MAX_NUM_CLASSES.div_ceil(32);
/// `Classify::InitAdaptiveClassifier` (5.5.4) after `ReadIntTemplates` rejected the component
const MSG_BAD_INTTEMP: &str =
    "Error: invalid inttemp component in traineddata, cannot initialize the legacy engine.";
/// Prefix of [`OsdModel::from_bytes`] errors from the unicharset component
const UNICHARSET_ERR: &str = "unicharset: ";

/// The lines Tesseract 5.5.4 writes before `Failed loading language 'osd'` when [`OsdModel::from_bytes`]
/// failed with `err` (`path`: the traineddata path as Tesseract prints it); `None` if Tesseract's
/// message for that condition is not known.
pub fn tesseract_load_messages(err: &str, path: &str) -> Option<Vec<String>> {
    if let Some(inner) = err.strip_prefix(UNICHARSET_ERR) {
        // init_tesseract_lang_data: the unicharset did not load -> treated as missing legacy components
        let mut v: Vec<String> = crate::model::tesseract_load_message(inner)
            .map(str::to_string)
            .into_iter()
            .collect();
        v.push(format!(
            "Error: Tesseract (legacy) engine requested, but components are not present in {path}!!"
        ));
        return Some(v);
    }
    if err.starts_with("Error: invalid counts ") {
        return Some(err.lines().map(str::to_string).collect());
    }
    None
}

/// traineddata component numbers (TessdataType)
const TESSDATA_UNICHARSET: usize = 1;
const TESSDATA_INTTEMP: usize = 3;
const TESSDATA_PFFMTABLE: usize = 4;
const TESSDATA_NORMPROTO: usize = 5;
const TESSDATA_SHAPE_TABLE: usize = 13;

/// INT_PROTO_STRUCT
#[derive(Clone, Copy, Debug, Default)]
pub struct IntProto {
    pub a: i8,
    pub b: u8,
    pub c: i8,
    pub angle: u8,
    /// `Configs[0]` (the matcher uses only the first word)
    pub configs0: u32,
}

/// PROTO_SET_STRUCT
#[derive(Clone, Debug)]
pub struct ProtoSet {
    /// ProtoPruner[NUM_PP_PARAMS][NUM_PP_BUCKETS][WERDS_PER_PP_VECTOR] flattened
    pub pruner: Vec<u32>,
    pub protos: Vec<IntProto>,
}

/// INT_CLASS_STRUCT
#[derive(Clone, Debug)]
pub struct IntClass {
    pub num_protos: u16,
    pub num_configs: u8,
    pub config_lengths: [u16; MAX_NUM_CONFIGS],
    pub proto_lengths: Vec<u8>,
    pub proto_sets: Vec<ProtoSet>,
    pub font_set_id: i32,
}

/// INT_TEMPLATES_STRUCT
#[derive(Clone, Debug)]
pub struct IntTemplates {
    pub num_classes: usize,
    /// CLASS_PRUNER_STRUCTs (each CP_WORDS words)
    pub class_pruners: Vec<Vec<u32>>,
    /// Same table in bucket-major layout: `cp_rows[bucket * class_pruners.len() + p]` = pruner `p`'s two
    /// words in that bucket (`w0 | w1 << 32`). `ComputeScores` reads a single contiguous row per feature.
    pub cp_rows: Vec<u64>,
    pub classes: Vec<IntClass>,
}

/// Converts `class_pruners` into bucket-major `u64` rows (see [`IntTemplates::cp_rows`]).
pub fn cp_rows_of(class_pruners: &[Vec<u32>]) -> Vec<u64> {
    let np = class_pruners.len();
    let nb = CP_WORDS / WERDS_PER_CP_VECTOR;
    let mut rows = vec![0u64; nb * np];
    for (p, cp) in class_pruners.iter().enumerate() {
        for b in 0..nb {
            rows[b * np + p] = cp[2 * b] as u64 | (cp[2 * b + 1] as u64) << 32;
        }
    }
    rows
}

/// An elliptical prototype in normproto (only mean and weight `1/variance` are needed)
#[derive(Clone, Copy, Debug)]
pub struct NormProto {
    pub mean: [f32; 4],
    pub weight: [f32; 4],
}

/// OSD model: legacy classifier templates and unicharset.
#[derive(Clone, Debug)]
pub struct OsdModel {
    /// unichar representations and mapping (id 0 = " ")
    pub us: UnicharsetExt,
    /// unichar -> script id (`get_script`)
    pub script_of: Vec<i32>,
    /// whether the unichar is a fragment (`get_fragment != nullptr`)
    pub fragment: Vec<bool>,
    /// script table (0 = "NULL"); includes Fraktur/Japanese/Korean added by ScriptDetector
    pub scripts: Vec<String>,
    pub templates: IntTemplates,
    /// CharNormCutoffs (by class id; MAX_NUM_CLASSES long)
    pub cutoffs: Vec<u16>,
    /// NormProtos->Protos (by unichar id; empty = none)
    pub norm_protos: Vec<Vec<NormProto>>,
    /// fontinfo_table_ properties (bit 16 = fraktur)
    pub font_props: Vec<u32>,
    /// fontset_table_
    pub font_sets: Vec<Vec<i32>>,
    /// `IntegerMatcher` similarity -> evidence table
    pub(crate) se_table: [u8; 512],
}

/// Little-endian binary reader (TFile::FReadEndian, little-endian file).
struct Bin<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Bin<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.p + n > self.d.len() {
            return Err("inttemp: unexpected end of file".into());
        }
        let s = &self.d[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i32(&mut self) -> Result<i32, String> {
        Ok(self.u32()? as i32)
    }
}

/// Text component lines (TFile::FGets; line endings are dropped).
fn lines(t: &[u8]) -> impl Iterator<Item = &[u8]> {
    t.split(|&b| b == b'\n')
}

fn toks(l: &[u8]) -> Vec<&str> {
    l.split(|b| b.is_ascii_whitespace())
        .filter(|t| !t.is_empty())
        .map(|t| std::str::from_utf8(t).unwrap_or(""))
        .collect()
}

/// `CHAR_FRAGMENT::parse_from_string(s) != nullptr`
pub fn is_fragment(s: &[u8]) -> bool {
    const MIN_LEN: usize = 6; // CHAR_FRAGMENT::kMinLen
    if s.len() < MIN_LEN || s[0] != b'|' {
        return false;
    }
    let mut p = 1usize;
    let mut step = 0usize;
    while p + step < s.len() && s[p + step] != b'|' {
        step += crate::unichar::utf8_step(s[p + step]).max(1);
    }
    if step == 0 || step > crate::unichar::UNICHAR_LEN {
        return false;
    }
    p += step;
    for i in 0..2 {
        if p >= s.len() || s[p] != b'|' {
            if !(i == 1 && p < s.len() && s[p] == b'n') {
                return false;
            }
        }
        p += 1;
        // strtol: optional whitespace/sign + digits
        let mut q = p;
        while q < s.len() && s[q].is_ascii_whitespace() {
            q += 1;
        }
        if q < s.len() && (s[q] == b'+' || s[q] == b'-') {
            q += 1;
        }
        let ds = q;
        while q < s.len() && s[q].is_ascii_digit() {
            q += 1;
        }
        if q > ds {
            p = q;
        }
    }
    p == s.len()
}

impl OsdModel {
    /// Loads from an `osd.traineddata` file.
    pub fn load(path: impl AsRef<std::path::Path>) -> Result<OsdModel, String> {
        let data = std::fs::read(path.as_ref())
            .map_err(|e| format!("{}: {e}", path.as_ref().display()))?;
        Self::from_bytes(&data)
    }

    /// Loads from an in-memory traineddata (legacy components required).
    pub fn from_bytes(data: &[u8]) -> Result<OsdModel, String> {
        let comps = crate::model::split_traineddata(data)?;
        if comps.get(TESSDATA_SHAPE_TABLE).is_some_and(|c| c.is_some()) {
            return Err("shapetable-component legacy models not supported for OSD".into());
        }
        let get = |i: usize, name: &str| {
            comps.get(i).and_then(|c| c.as_deref()).ok_or_else(|| {
                format!("missing {name} component in traineddata (legacy OSD model required)")
            })
        };
        let (us, script_of, fragment, mut scripts) =
            load_unicharset(get(TESSDATA_UNICHARSET, "unicharset")?)
                .map_err(|e| format!("{UNICHARSET_ERR}{e}"))?;
        let (templates, font_props, font_sets) =
            read_int_templates(get(TESSDATA_INTTEMP, "inttemp")?)?;
        let cutoffs = read_cutoffs(get(TESSDATA_PFFMTABLE, "pffmtable")?, &us)?;
        let norm_protos = read_norm_protos(get(TESSDATA_NORMPROTO, "normproto")?, &us)?;
        // ScriptDetector constructor (osdetect.cpp) adds these scripts to the unicharset (add_script).
        for s in [
            "Katakana", "Hiragana", "Han", "Hangul", "Latin", "Fraktur", "Japanese", "Korean",
        ] {
            add_script(&mut scripts, s);
        }
        Ok(OsdModel {
            us,
            script_of,
            fragment,
            scripts,
            templates,
            cutoffs,
            norm_protos,
            font_props,
            font_sets,
            se_table: super::classify::similarity_evidence_table(),
        })
    }

    /// unicharset size
    pub fn unicharset_size(&self) -> usize {
        self.us.len()
    }

    /// `UNICHARSET::get_script_from_script_id` (out of range -> "NULL")
    pub fn script_name(&self, id: i32) -> &str {
        if id < 0 || id as usize >= self.scripts.len() {
            "NULL"
        } else {
            &self.scripts[id as usize]
        }
    }

    /// `UNICHARSET::get_script_id_from_name` (0 if absent)
    pub fn script_id(&self, name: &str) -> i32 {
        self.scripts
            .iter()
            .position(|s| s == name)
            .map_or(0, |i| i as i32)
    }

    /// `id_to_unichar` representation (bytes)
    pub fn unichar(&self, id: i32) -> &[u8] {
        if id < 0 || id as usize >= self.us.reps.len() {
            b""
        } else {
            &self.us.reps[id as usize]
        }
    }

    /// `AddAllScriptsConverted(sid_set, osd_set)`: converts the recognition language's script names (in
    /// unicharset script-table order, excluding "NULL") into OSD script ids. Scripts absent from OSD become 0.
    pub fn allowed_scripts<'s>(&self, script_names: impl IntoIterator<Item = &'s str>) -> Vec<i32> {
        script_names
            .into_iter()
            .filter(|s| *s != "NULL")
            .map(|s| self.script_id(s))
            .collect()
    }
}

/// `UNICHARSET::add_script`
fn add_script(t: &mut Vec<String>, s: &str) -> i32 {
    if let Some(i) = t.iter().position(|x| x == s) {
        return i as i32;
    }
    t.push(s.to_string());
    (t.len() - 1) as i32
}

/// Script field of a unicharset line (`load_via_fgets` fallback order).
fn line_script<'a>(tk: &[&'a str]) -> &'a str {
    if tk.len() < 3 {
        return "NULL";
    }
    let commas = tk[2].bytes().filter(|&b| b == b',').count();
    if (commas == 9 || commas == 3)
        && tk.len() >= 4
        && tk[2]
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_digit() || b == b'-')
    {
        tk[3]
    } else {
        tk[2]
    }
}

/// `UNICHARSET::load_via_fgets`: unichars, script table and fragment flags.
/// [`unicharset_script_names`] is used to extract the script names (in table order) from the
/// recognition language's unicharset text.
fn load_unicharset(
    text: &[u8],
) -> Result<(UnicharsetExt, Vec<i32>, Vec<bool>, Vec<String>), String> {
    let us = UnicharsetExt::parse(text)?;
    let n = us.len();
    let mut scripts = vec!["NULL".to_string()];
    let mut script_of = vec![0i32; n];
    let mut ls = lines(text);
    let cnt: usize = String::from_utf8_lossy(ls.next().unwrap_or_default())
        .trim()
        .parse()
        .map_err(|_| "unicharset size")?;
    for id in 0..cnt {
        let l = ls.next().ok_or("unicharset too short")?;
        let tk = toks(l);
        let sid = add_script(&mut scripts, line_script(&tk));
        if id < n {
            script_of[id] = sid;
        }
    }
    let fragment = us.reps.iter().map(|r| is_fragment(r)).collect();
    Ok((us, script_of, fragment, scripts))
}

/// Script table of the unicharset text (`UNICHARSET` script id order; 0 = "NULL"). Used in PSM 1/12 to
/// pass the recognition language's scripts to [`OsdModel::allowed_scripts`].
pub fn unicharset_script_names(text: &[u8]) -> Vec<String> {
    let mut scripts = vec!["NULL".to_string()];
    let mut ls = lines(text);
    let cnt: usize = String::from_utf8_lossy(ls.next().unwrap_or_default())
        .trim()
        .parse()
        .unwrap_or(0);
    for _ in 0..cnt {
        let Some(l) = ls.next() else { break };
        let tk = toks(l);
        add_script(&mut scripts, line_script(&tk));
    }
    scripts
}

/// `Classify::ReadIntTemplates` (version >= 2, little-endian) + fontinfo/fontset tables.
fn read_int_templates(d: &[u8]) -> Result<(IntTemplates, Vec<u32>, Vec<Vec<i32>>), String> {
    let mut r = Bin { d, p: 0 };
    let unicharset_size = r.u32()?;
    let mut version_id = r.i32()?;
    let num_class_pruners = r.u32()? as usize;
    let num_classes;
    if version_id < 0 {
        version_id = -version_id;
        num_classes = r.u32()? as usize;
    } else {
        num_classes = version_id as usize;
    }
    // 5.5.4: counts that would overflow the fixed-size arrays are rejected (before the version handling)
    if unicharset_size as usize > MAX_NUM_CLASSES
        || num_class_pruners > MAX_NUM_CLASS_PRUNERS
        || num_classes > MAX_NUM_CLASSES
    {
        return Err(format!(
            "Error: invalid counts in inttemp: unicharset_size={unicharset_size}, NumClassPruners={num_class_pruners}, NumClasses={num_classes}\n{MSG_BAD_INTTEMP}"
        ));
    }
    if version_id < 3 {
        return Err(format!("inttemp version {version_id} not supported"));
    }
    let mut class_pruners = Vec::with_capacity(num_class_pruners);
    for _ in 0..num_class_pruners {
        let b = r.take(CP_WORDS * 4)?;
        class_pruners.push(
            b.chunks_exact(4)
                .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
                .collect::<Vec<u32>>(),
        );
    }
    let mut classes = Vec::with_capacity(num_classes);
    for _ in 0..num_classes {
        let num_protos = r.u16()?;
        let num_proto_sets = r.u8()?;
        let num_configs = r.u8()?;
        let nc = if version_id < 4 {
            MAX_NUM_CONFIGS
        } else {
            num_configs as usize
        };
        if num_protos as usize > MAX_NUM_PROTOS
            || num_proto_sets as usize > MAX_NUM_PROTOS / PROTOS_PER_PROTO_SET
            || nc > MAX_NUM_CONFIGS
        {
            return Err(format!(
                "Error: invalid counts for class {} in inttemp: NumProtos={num_protos}, NumProtoSets={num_proto_sets}, NumConfigs={num_configs}\n{MSG_BAD_INTTEMP}",
                classes.len()
            ));
        }
        let mut config_lengths = [0u16; MAX_NUM_CONFIGS];
        for cl in config_lengths.iter_mut().take(nc) {
            *cl = r.u16()?;
        }
        let np = num_proto_sets as usize * PROTOS_PER_PROTO_SET;
        let proto_lengths = r.take(np)?.to_vec();
        let mut proto_sets = Vec::with_capacity(num_proto_sets as usize);
        for _ in 0..num_proto_sets {
            let b = r.take(PP_WORDS * 4)?;
            let pruner = b
                .chunks_exact(4)
                .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
                .collect();
            let mut protos = Vec::with_capacity(PROTOS_PER_PROTO_SET);
            for _ in 0..PROTOS_PER_PROTO_SET {
                let a = r.u8()? as i8;
                let b = r.u8()?;
                let c = r.u8()? as i8;
                let angle = r.u8()?;
                let configs0 = r.u32()?;
                let _configs1 = r.u32()?;
                protos.push(IntProto {
                    a,
                    b,
                    c,
                    angle,
                    configs0,
                });
            }
            proto_sets.push(ProtoSet { pruner, protos });
        }
        let font_set_id = if version_id < 4 { -1 } else { r.i32()? };
        if (num_protos as usize) > np {
            return Err("inttemp: invalid prototype count".into());
        }
        classes.push(IntClass {
            num_protos,
            num_configs,
            config_lengths,
            proto_lengths,
            proto_sets,
            font_set_id,
        });
    }
    let mut font_props = Vec::new();
    let mut font_sets = Vec::new();
    if version_id >= 4 {
        // fontinfo_table_.read(read_info)
        let _reserved = r.i32()?;
        let n = r.i32()?.max(0);
        for _ in 0..n {
            let len = r.u32()? as usize;
            if len > 100000 {
                return Err("inttemp: font name too long".into());
            }
            r.take(len)?;
            font_props.push(r.u32()?);
        }
        if version_id >= 5 {
            // fontinfo_table_.read(read_spacing_info): OSD does not use it; skipped in order to reach
            // the fontset table (the GenericVector::read header is read again).
            let _reserved = r.i32()?;
            let n = r.i32()?.max(0);
            for _ in 0..n {
                let vec_size = r.u32()?;
                if vec_size > 1_000_000 {
                    return Err("inttemp: range vector too large".into());
                }
                for _ in 0..vec_size {
                    r.take(4)?; // x_gap_before (i16) + x_gap_after (i16)
                    let kern_size = r.i32()?;
                    if kern_size > 0 {
                        let k = r.u32()? as usize; // kerned_unichar_ids
                        r.take(k * 4)?;
                        let g = r.u32()? as usize; // kerned_x_gaps (i16)
                        r.take(g * 2)?;
                    }
                }
            }
        }
        // fontset_table_.read(DeSerialize(vector<int>))
        let _reserved = r.i32()?;
        let n = r.i32()?.max(0);
        for _ in 0..n {
            let k = r.u32()? as usize;
            if k > 50_000_000 {
                return Err("inttemp: fontset too large".into());
            }
            let mut v = Vec::with_capacity(k);
            for _ in 0..k {
                v.push(r.i32()?);
            }
            font_sets.push(v);
        }
    }
    let cp_rows = cp_rows_of(&class_pruners);
    Ok((
        IntTemplates {
            num_classes,
            class_pruners,
            cp_rows,
            classes,
        },
        font_props,
        font_sets,
    ))
}

/// `Classify::ReadNewCutoffs` (no shape table)
fn read_cutoffs(t: &[u8], us: &UnicharsetExt) -> Result<Vec<u16>, String> {
    let mut cutoffs = vec![MAX_CUTOFF; MAX_NUM_CLASSES];
    for l in lines(t) {
        let tk = toks(l);
        if tk.len() < 2 {
            break;
        }
        let Ok(c) = tk[1].parse::<i32>() else { break };
        let id = if tk[0] == "NULL" {
            us.unichar_to_id(b" ")
        } else {
            us.unichar_to_id(tk[0].as_bytes())
        };
        if id < 0 || id as usize >= MAX_NUM_CLASSES {
            return Err(format!("pffmtable: unknown class {}", tk[0]));
        }
        cutoffs[id as usize] = c as u16;
    }
    Ok(cutoffs)
}

/// `Classify::ReadNormProtos`
fn read_norm_protos(t: &[u8], us: &UnicharsetExt) -> Result<Vec<Vec<NormProto>>, String> {
    let mut out = vec![Vec::new(); us.len()];
    let mut ls = lines(t);
    // ReadSampleSize + ReadParamDesc
    let n: usize = toks(ls.next().ok_or("normproto empty")?)
        .first()
        .and_then(|s| s.parse().ok())
        .ok_or("normproto size")?;
    if n != 4 {
        return Err(format!("normproto size {n} (expected 4)"));
    }
    for _ in 0..n {
        ls.next()
            .ok_or("incomplete normproto parameter definition")?;
    }
    let floats = |l: Option<&[u8]>| -> Result<[f32; 4], String> {
        let tk = toks(l.ok_or("normproto: end of file")?);
        let mut v = [0f32; 4];
        for (i, x) in v.iter_mut().enumerate() {
            *x = tk
                .get(i)
                .and_then(|s| s.parse::<f32>().ok())
                .ok_or("normproto: could not read number")?;
        }
        Ok(v)
    };
    while let Some(l) = ls.next() {
        let tk = toks(l);
        if tk.len() < 2 {
            continue;
        }
        let Ok(num) = tk[1].parse::<i32>() else {
            continue;
        };
        let id = us.unichar_to_id(tk[0].as_bytes());
        for _ in 0..num.max(0) {
            // ReadPrototype: "significant elliptical N", mean, variance
            let h = toks(ls.next().ok_or("normproto: end of file")?);
            if h.len() < 3 || !h[1].starts_with('e') {
                return Err("normproto: only elliptical prototypes supported".into());
            }
            let mean = floats(ls.next())?;
            let var = floats(ls.next())?;
            let weight = [
                1.0f32 / var[0],
                1.0f32 / var[1],
                1.0f32 / var[2],
                1.0f32 / var[3],
            ];
            if id >= 0 {
                out[id as usize].push(NormProto { mean, weight });
            }
        }
    }
    Ok(out)
}
