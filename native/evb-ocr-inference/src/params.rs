// Modified by EVB Viewer: removed unused CLI diagnostics.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccutil/params.cpp, src/ccutil/params.h, src/ccmain/tessedit.cpp
//   (C) Copyright 1991, Hewlett-Packard Ltd.
//   (C) Copyright 1992, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Tesseract parameters (roadmap 3.6).
//!
//! - Type-aware registration: all `*_VAR` / `*_MEMBER` parameters of Tesseract 5.5.4 (name, type, default,
//!   description) are in `params_table.rs`; the table is generated from source with `ref/lang/gen_params.py` and its order
//!   is the registration order of `tesseract --print-parameters`.
//! - Every parameter is accepted, stored and listed, but not every one has an effect in tesseroxide:
//!   [`ParamDef::support`], docs/parameters.md in the repository.
//! - `ParamUtils::SetParam` semantics are bit-exact: a string parameter may take an empty value; integer/decimal
//!   are parsed with the rules of `std::stringstream >>` (libc++) (an invalid value becomes 0!), a boolean value
//!   looks only at the first character (`TtYy1` / `FfNn0`).
//! - Config files: `ParamUtils::ReadParamsFromFp` (lines starting with `#`, `\r`, `\n` are skipped; the name up to the first
//!   space/tab, the value up to end of line with leading spaces skipped — trailing spaces are preserved)
//!   and the `Tesseract::read_config_file` search order (`<datadir>/configs/`, `<datadir>/tessconfigs/`, name).
//! - `print_parameters`: `ParamUtils::PrintParams` format (`name\tvalue\tdescription`, decimals with `%g`).
//! - Engine wiring: [`Params::line_options`] (`engine::Options`), [`load_engine`] (user
//!   dictionaries, `lstm_use_matrix`), [`apply_charset_filter`] (whitelist/blacklist), [`interword_spaces`]
//!   (`preserve_interword_spaces`).
//! - `load_system_dawg` / `load_punc_dawg` / `load_number_dawg`: in Tesseract 5.5.4 the LSTM dictionary
//!   is built with `new Dict(&ccutil_)` using LSTMRecognizer's OWN parameters and only `user_words_*` /
//!   `user_patterns_*` are copied from the Tesseract parameters (`LoadDictionary` -> `ResetFrom`). Therefore
//!   `-c load_system_dawg=0` does NOT affect the LSTM path (verified with the CLI: output byte-for-byte identical to the default);
//!   tesseroxide does not apply it either (classified as legacy). The `Dict::load_selected` API can additionally be used.
//!
//! In Tesseract global (`*_VAR`) parameters are shared by all languages, member (`*_MEMBER`) parameters are per
//! language; see `multilang::MultiEngine::load`.
use crate::beam::Word;
use crate::dict::{DawgSelection, Dict, StopperParams, UserDicts};
use crate::engine::{Engine, Options};
use crate::error::{Error, Result};
use crate::model::{TESSDATA_LSTM_UNICHARSET, split_traineddata};
use crate::unichar::UnicharsetExt;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[path = "params_table.rs"]
mod table;

/// TessdataType TESSDATA_LANG_CONFIG (the language config inside traineddata)
pub const TESSDATA_LANG_CONFIG: usize = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamType {
    Int,
    Bool,
    Str,
    Double,
}

/// A parameter declaration (from the Tesseract source).
#[derive(Debug)]
pub struct ParamDef {
    pub name: &'static str,
    pub ty: ParamType,
    /// default value in `print-parameters` format
    pub default: &'static str,
    pub desc: &'static str,
    /// source file where it is declared (relative to ref/tesseract/src)
    pub file: &'static str,
    /// `*_INIT_MEMBER`: settable only at initialization
    pub init_only: bool,
    /// `*_VAR` (global; shared by all languages)
    pub global: bool,
}

impl ParamDef {
    /// Param::is_debug: the name contains "debug" or "display"
    pub fn is_debug(&self) -> bool {
        self.name.contains("debug") || self.name.contains("display")
    }
    /// support status in tesseroxide
    pub fn support(&self) -> Support {
        support_of(self)
    }
}

/// The parameter's status in tesseroxide; docs/parameters.md in the repository lists every parameter by status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    /// applied by line recognition, the dictionaries and the language choice
    Supported,
    /// applied by the named part: "layout" (page layout, binarization, OSD), "render" (output files) or "cli"
    /// (input pages, messages)
    Delegated(&'static str),
    /// accepted and stored, but not implemented in tesseroxide: changing it has no effect, although Tesseract
    /// uses it outside the legacy engine
    NotImplemented,
    /// accepted and stored; the command line stops with an error when it is set (training modes, UNLV output)
    Refused,
    /// accepted, no effect: Tesseract uses it only in the legacy engine, for training or UNLV output, or not at
    /// all; what its LSTM engine recognizes does not depend on it there either
    Legacy,
    /// accepted, no effect: debugging aid (messages, windows, debug files)
    Debug,
}

/// Value
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Int(i32),
    Bool(bool),
    Str(String),
    Double(f64),
}

impl Value {
    fn parse_default(ty: ParamType, s: &str) -> Value {
        match ty {
            ParamType::Int => Value::Int(s.parse().unwrap_or(0)),
            ParamType::Bool => Value::Bool(s == "1"),
            ParamType::Str => Value::Str(s.to_string()),
            ParamType::Double => Value::Double(s.parse().unwrap_or(0.0)),
        }
    }
    /// ParamUtils::PrintParams / GetParamAsString format
    pub fn to_tess_string(&self) -> String {
        match self {
            Value::Int(v) => v.to_string(),
            Value::Bool(b) => {
                if *b {
                    "1".into()
                } else {
                    "0".into()
                }
            }
            Value::Str(s) => s.clone(),
            Value::Double(d) => fmt_g(*d),
        }
    }
}

/// All parameter definitions (in print-parameters order).
pub fn defs() -> &'static [ParamDef] {
    table::TABLE
}

fn index() -> &'static HashMap<&'static str, usize> {
    static IDX: OnceLock<HashMap<&'static str, usize>> = OnceLock::new();
    IDX.get_or_init(|| {
        table::TABLE
            .iter()
            .enumerate()
            .map(|(i, d)| (d.name, i))
            .collect()
    })
}

/// Definition by name
pub fn find(name: &str) -> Option<&'static ParamDef> {
    index().get(name).map(|&i| &table::TABLE[i])
}

// ---------------------------------------------------------------- support classification
// The lists name exactly the parameters whose value reaches the recognition, the layout or the output; the unit
// test `applied_parameters_are_read` compares them with the places that read a parameter. What changing the
// others does in Tesseract was measured, see docs/parameters.md.

/// line recognition, dictionaries, language choice
const SUPPORTED: &[&str] = &[
    "tessedit_char_whitelist",
    "tessedit_char_blacklist",
    "tessedit_char_unblacklist",
    "preserve_interword_spaces",
    "user_words_file",
    "user_words_suffix",
    "user_patterns_file",
    "user_patterns_suffix",
    "lstm_use_matrix",
    "lstm_choice_mode",
    "lstm_choice_iterations",
    "lstm_rating_coefficient",
    "invert_threshold",
    "tessedit_do_invert",
    "tessedit_load_sublangs",
    "classify_max_rating_ratio",
    "classify_max_certainty_margin",
    "stopper_nondict_certainty_base",
    "stopper_smallword_size",
    "stopper_certainty_per_char",
    "stopper_no_acceptable_choices",
    "tessedit_write_params_to_file",
];
/// output files
const RENDER: &[&str] = &[
    "tessedit_create_txt",
    "tessedit_create_hocr",
    "tessedit_create_alto",
    "tessedit_create_page_xml",
    "tessedit_create_lstmbox",
    "tessedit_create_tsv",
    "tessedit_create_wordstrbox",
    "tessedit_create_pdf",
    "tessedit_create_boxfile",
    "textonly_pdf",
    "hocr_font_info",
    "hocr_char_boxes",
    "page_separator",
    "page_xml_polygon",
    "page_xml_level",
    "document_title",
    "jpg_quality",
];
/// input pages, messages
const CLI: &[&str] = &["tessedit_page_number", "debug_file"];
/// page layout, binarization, orientation and script detection
const LAYOUT: &[&str] = &[
    "tessedit_pageseg_mode",
    "user_defined_dpi",
    "min_characters_to_try",
    "min_orientation_margin",
    "thresholding_method",
    "thresholding_window_size",
    "thresholding_kfactor",
    "thresholding_tile_size",
    "thresholding_smooth_kernel_size",
    "thresholding_score_fraction",
    "pageseg_devanagari_split_strategy",
    "ocr_devanagari_split_strategy",
    "edges_max_children_per_outline",
    "edges_max_children_layers",
    "edges_children_count_limit",
    "edges_use_new_outline_complexity",
    "edges_children_fix",
    "textord_force_make_prop_words",
    "textord_max_noise_size",
    "textord_no_rejects",
    "textord_noise_normratio",
    "textord_noise_rejwords",
    "textord_noise_rowratio",
    "textord_noise_sizelimit",
    "textord_noise_syfract",
    "textord_single_height_mode",
    "textord_tabfind_aligned_gap_fraction",
    "textord_tabfind_vertical_text_ratio",
    "textord_tabvector_vertical_box_ratio",
    "textord_tabvector_vertical_gap_fraction",
    "textord_use_cjk_fp_model",
    "textord_words_default_minspace",
    "textord_words_min_minspace",
    "tosp_min_sane_kn_sp",
    "tosp_fuzzy_space_factor",
    "tosp_kern_gap_factor1",
    "tosp_kern_gap_factor2",
    "tosp_force_wordbreak_on_punct",
    "tosp_old_sp_kn_th_factor",
    "tosp_old_to_constrain_sp_kn",
    "tosp_old_to_method",
    "tosp_only_small_gaps_for_kern",
    "tosp_use_pre_chopping",
];
/// the command line stops with an error: training modes, UNLV output
const REFUSED: &[&str] = &[
    "tessedit_ambigs_training",
    "tessedit_make_boxes_from_boxes",
    "tessedit_resegment_from_boxes",
    "tessedit_train_line_recognizer",
    "tessedit_write_unlv",
];
/// debugging aids whose name says neither "debug" nor "display"
const DEBUG: &[&str] = &[
    "equationdetect_save_bi_image",
    "equationdetect_save_merged_image",
    "equationdetect_save_seed_image",
    "equationdetect_save_spt_image",
    "log_level",
    "tessedit_dump_choices",
    "tessedit_dump_pageseg_images",
    "textord_tabfind_only_strokewidths",
    "textord_test_landscape",
    "textord_test_x",
    "textord_test_y",
    "textord_testregion_bottom",
    "textord_testregion_left",
    "textord_testregion_right",
    "textord_testregion_top",
    "wordrec_blob_pause",
];
/// declared in Tesseract's layout code (`textord/`), but used nowhere or only in functions that nothing calls
const UNUSED_LAYOUT: &[&str] = &[
    "pitsync_offset_freecut_fraction",
    "textord_words_definite_spread",
    "textord_words_initial_lower",
    "textord_words_initial_upper",
    "textord_words_minlarge",
];
/// used by Tesseract outside `textord/` and the legacy engine, not implemented here
const NOT_IMPLEMENTED: &[&str] = &[
    "curl_cookiefile",
    "curl_timeout",
    "dotproduct",
    "enable_noise_removal",
    "pageseg_apply_music_mask",
    "paragraph_text_based",
    "stream_filelist",
    "tessedit_init_config_only",
    "tessedit_ocr_engine_mode",
    "tessedit_resegment_from_line_boxes",
    "tessedit_train_from_boxes",
    "tessedit_write_images",
    "textord_equation_detect",
    "textord_tabfind_force_vertical_text",
    "textord_tabfind_vertical_text",
];

fn support_of(d: &ParamDef) -> Support {
    let n = d.name;
    if SUPPORTED.contains(&n) {
        Support::Supported
    } else if RENDER.contains(&n) {
        Support::Delegated("render")
    } else if CLI.contains(&n) {
        Support::Delegated("cli")
    } else if LAYOUT.contains(&n) {
        Support::Delegated("layout")
    } else if REFUSED.contains(&n) {
        Support::Refused
    } else if d.is_debug()
        || DEBUG.contains(&n)
        || n.starts_with("editor_")
        || n.contains("_show_")
        || n.starts_with("test_pt")
    {
        Support::Debug
    } else if NOT_IMPLEMENTED.contains(&n)
        || d.file.starts_with("textord/") && !UNUSED_LAYOUT.contains(&n)
    {
        Support::NotImplemented
    } else {
        Support::Legacy
    }
}

// ---------------------------------------------------------------- value set
/// SetParam constraint (params.h SetParamConstraint)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Constraint {
    None,
    DebugOnly,
    NonDebugOnly,
    NonInitOnly,
}

/// Parameter values of a Tesseract instance (language).
#[derive(Clone, Debug)]
pub struct Params {
    vals: Vec<Value>,
    /// indices of the parameters set by a config file other than Tesseract's own, see [`Params::ignored`]
    from_files: Vec<usize>,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            vals: table::TABLE
                .iter()
                .map(|d| Value::parse_default(d.ty, d.default))
                .collect(),
            from_files: vec![],
        }
    }
}

impl Params {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        index().get(name).map(|&i| &self.vals[i])
    }

    /// ParamUtils::GetParamAsString
    pub fn get_as_string(&self, name: &str) -> Option<String> {
        self.get(name).map(Value::to_tess_string)
    }

    /// Integer parameter (0 if absent or of a different type)
    pub fn int(&self, name: &str) -> i32 {
        if let Some(Value::Int(v)) = self.get(name) {
            *v
        } else {
            0
        }
    }
    pub fn bool(&self, name: &str) -> bool {
        matches!(self.get(name), Some(Value::Bool(true)))
    }
    pub fn double(&self, name: &str) -> f64 {
        if let Some(Value::Double(v)) = self.get(name) {
            *v
        } else {
            0.0
        }
    }
    pub fn str(&self, name: &str) -> &str {
        if let Some(Value::Str(v)) = self.get(name) {
            v
        } else {
            ""
        }
    }

    /// ParamUtils::SetParam (unconstrained). Returns: whether the parameter was found.
    pub fn set(&mut self, name: &str, value: &str) -> bool {
        self.set_with(name, value, Constraint::None)
    }

    /// ParamUtils::SetParam
    pub fn set_with(&mut self, name: &str, value: &str, c: Constraint) -> bool {
        // C string: ends at the first NUL
        let value = value.split('\0').next().unwrap_or("");
        let Some(&i) = index().get(name) else {
            return false;
        };
        let d = &table::TABLE[i];
        let ok = match c {
            Constraint::None => true,
            Constraint::DebugOnly => d.is_debug(),
            Constraint::NonDebugOnly => !d.is_debug(),
            Constraint::NonInitOnly => !d.init_only,
        };
        match d.ty {
            ParamType::Str => {
                if ok {
                    self.vals[i] = Value::Str(value.to_string());
                }
                return true;
            }
            _ if value.is_empty() => return false,
            ParamType::Int => {
                if ok {
                    let v = parse_cxx_int(value);
                    if v != i32::MIN {
                        self.vals[i] = Value::Int(v);
                    }
                }
            }
            ParamType::Bool => {
                if ok {
                    match value.as_bytes()[0] {
                        b'T' | b't' | b'Y' | b'y' | b'1' => self.vals[i] = Value::Bool(true),
                        b'F' | b'f' | b'N' | b'n' | b'0' => self.vals[i] = Value::Bool(false),
                        _ => {}
                    }
                }
            }
            ParamType::Double => {
                if ok {
                    let v = parse_cxx_double(value);
                    if !v.is_nan() {
                        self.vals[i] = Value::Double(v);
                    }
                }
            }
        }
        true
    }

    /// ParamUtils::ReadParamsFromFp: applies the config contents. Returns: names of parameters not found
    /// (Tesseract writes `"Warning: Parameter not found: <name>"` for each of them).
    pub fn read_config(&mut self, bytes: &[u8], c: Constraint) -> Vec<String> {
        self.read_config_lines(bytes, c, &mut |_, _, _| {})
    }

    /// [`Params::read_config`]; `on_set` is called with the name and value of every parameter that was found.
    fn read_config_lines(
        &mut self,
        bytes: &[u8],
        c: Constraint,
        on_set: &mut dyn FnMut(&mut Params, &str, &str),
    ) -> Vec<String> {
        let mut missing = vec![];
        let mut pos = 0;
        while pos < bytes.len() {
            // TFile::FGets(line, MAX_PATH)
            let start = pos;
            while pos - start + 1 < MAX_PATH && pos < bytes.len() {
                pos += 1;
                if bytes[pos - 1] == b'\n' {
                    break;
                }
            }
            let raw = &bytes[start..pos];
            let line = &raw[..raw.iter().position(|&b| b == 0).unwrap_or(raw.len())];
            if line.is_empty() || matches!(line[0], b'\r' | b'\n' | b'#') {
                continue;
            }
            // chomp_string
            let mut end = line.len();
            while end > 0 && matches!(line[end - 1], b'\n' | b'\r') {
                end -= 1;
            }
            let line = &line[..end];
            let name_end = line
                .iter()
                .position(|&b| b == b' ' || b == b'\t')
                .unwrap_or(line.len());
            let name = String::from_utf8_lossy(&line[..name_end]).into_owned();
            let mut v = name_end;
            if v < line.len() {
                v += 1;
                while v < line.len() && (line[v] == b' ' || line[v] == b'\t') {
                    v += 1;
                }
            }
            let value = String::from_utf8_lossy(&line[v..]).into_owned();
            if self.set_with(&name, &value, c) {
                on_set(self, &name, &value);
            } else {
                missing.push(name);
            }
        }
        missing
    }

    /// Tesseract::read_config_file: `<datadir>/configs/<name>`, otherwise `<datadir>/tessconfigs/<name>`, otherwise `<name>`.
    /// If the file cannot be opened, Tesseract writes `"read_params_file: Can't open <path>"` and continues: returns `Ok` + a warning.
    pub fn read_config_file(
        &mut self,
        datadir: Option<&Path>,
        name: &str,
        c: Constraint,
    ) -> Vec<String> {
        let path = resolve_config(datadir, name);
        match std::fs::read(&path) {
            Ok(b) => self
                .read_config_lines(&b, c, &mut |p, param, value| {
                    if let Some(&i) = index().get(param)
                        && !p.from_files.contains(&i)
                        && !is_stock_setting(name, param, value)
                    {
                        p.from_files.push(i);
                    }
                })
                .into_iter()
                .map(|n| format!("Warning: Parameter not found: {n}"))
                .collect(),
            Err(_) => vec![format!("read_params_file: Can't open {}", path.display())],
        }
    }

    /// ParamUtils::PrintParams (excluding the "Tesseract parameters:" header line)
    pub fn print_parameters(&self) -> String {
        let mut s = String::with_capacity(48 * 1024);
        for (d, v) in table::TABLE.iter().zip(&self.vals) {
            s.push_str(d.name);
            s.push('\t');
            s.push_str(&v.to_tess_string());
            s.push('\t');
            s.push_str(d.desc);
            s.push('\n');
        }
        s
    }

    /// Copies the global (`*_VAR`) parameter values from `other` here (GlobalParams sharing).
    pub fn copy_globals_from(&mut self, other: &Params) {
        for (i, d) in table::TABLE.iter().enumerate() {
            if d.global {
                self.vals[i] = other.vals[i].clone();
            }
        }
    }

    // ------------------------------------------------------------ engine mappings
    /// Line recognition options (Tesseract::LSTMRecognizeWord): threshold 0 if `tessedit_do_invert` is off;
    /// `lstm_choice_mode` / `lstm_choice_iterations`; PSM 13 (`PSM_RAW_LINE`) without crop, the others with the PSM 7 crop.
    /// Images are limited as in Tesseract, to 32767 pixels per side ([`Options::default`] has a lower limit);
    /// `max_scaled_width` stays at its default.
    pub fn line_options(&self) -> Options {
        Options {
            invert_threshold: if self.bool("tessedit_do_invert") {
                self.double("invert_threshold") as f32
            } else {
                0.0
            },
            tight_crop: self.int("tessedit_pageseg_mode") != 13,
            lstm_choice_mode: self.int("lstm_choice_mode"),
            lstm_choice_iterations: self.int("lstm_choice_iterations"),
            max_input_pixels: crate::engine::TESSERACT_MAX_PIXELS,
            ..Options::default()
        }
    }

    /// Dict::LoadLSTM dawg selection (`load_*_dawg`). NOTE: on the LSTM path Tesseract does not
    /// use these parameters (see the module docs); [`load_engine`] does not apply this.
    pub fn dawg_selection(&self) -> DawgSelection {
        DawgSelection {
            punc: self.bool("load_punc_dawg"),
            system: self.bool("load_system_dawg"),
            number: self.bool("load_number_dawg"),
        }
    }

    /// Stopper parameters (only when there is NO LSTM dictionary does Tesseract's own Dict use them)
    pub fn stopper(&self) -> StopperParams {
        StopperParams {
            nondict_certainty_base: self.double("stopper_nondict_certainty_base"),
            smallword_size: self.int("stopper_smallword_size"),
            certainty_per_char: self.double("stopper_certainty_per_char"),
            no_acceptable_choices: self.bool("stopper_no_acceptable_choices"),
        }
    }

    /// User dictionary file paths (Dict::LoadLSTM): `user_words_file` has priority, otherwise
    /// `<datadir>/<lang>.` + `user_words_suffix` (the same for patterns). `lang_prefix` = language_data_path_prefix.
    pub fn user_dict_paths(&self, lang_prefix: &str) -> (Option<PathBuf>, Option<PathBuf>) {
        let pick = |file: &str, suffix: &str| -> Option<PathBuf> {
            if !file.is_empty() {
                Some(PathBuf::from(file))
            } else if !suffix.is_empty() {
                Some(PathBuf::from(format!("{lang_prefix}{suffix}")))
            } else {
                None
            }
        };
        (
            pick(self.str("user_words_file"), self.str("user_words_suffix")),
            pick(
                self.str("user_patterns_file"),
                self.str("user_patterns_suffix"),
            ),
        )
    }
}

/// host.h MAX_PATH (config line buffer): PATH_MAX = 1024 on macOS, 4096 on Linux.
#[cfg(target_os = "macos")]
const MAX_PATH: usize = 1024;
#[cfg(not(target_os = "macos"))]
const MAX_PATH: usize = 4096;

/// Tesseract::read_config_file path resolution
pub fn resolve_config(datadir: Option<&Path>, name: &str) -> PathBuf {
    if let Some(d) = datadir {
        for sub in ["configs", "tessconfigs"] {
            let p = d.join(sub).join(name);
            if std::fs::File::open(&p).is_ok() {
                return p;
            }
        }
    }
    PathBuf::from(name)
}

/// The config files of Tesseract 5.5.4 (`tessdata/configs`, `tessdata/tessconfigs`) that set parameters which are
/// not implemented here, with those settings as written there. Whoever names such a config asks for its purpose,
/// not for these values, so [`Params::ignored`] leaves them out.
const STOCK_CONFIGS: &[(&str, &[(&str, &str)])] = &[
    ("box.train", STOCK_TRAINING),
    ("box.train.stderr", STOCK_TRAINING),
    ("get.images", &[("tessedit_write_images", "T")]),
    (
        "kannada",
        &[
            ("textord_skewsmooth_offset", "8"),
            ("textord_skewsmooth_offset2", "8"),
        ],
    ),
    ("linebox", &[("tessedit_resegment_from_line_boxes", "1")]),
    ("lstm.train", STOCK_TRAINING),
];
const STOCK_TRAINING: &[(&str, &str)] = &[
    ("textord_fast_pitch_test", "T"),
    ("edges_childarea", "0.65"),
    ("edges_boxarea", "0.9"),
    ("tessedit_train_from_boxes", "T"), // box.train, box.train.stderr
    ("tessedit_init_config_only", "T"), // lstm.train
];

/// Whether the config `name` is one of Tesseract's own and sets `param` to `value` there.
fn is_stock_setting(name: &str, param: &str, value: &str) -> bool {
    let file = Path::new(name).file_name();
    STOCK_CONFIGS
        .iter()
        .filter(|(n, _)| file.is_some_and(|f| f == *n))
        .any(|(_, set)| set.contains(&(param, value.trim_end())))
}

/// libc++ `istream >> int`: leading whitespace is skipped, sign + decimal digits; 0 if there are no digits
/// (C++11 writes 0 on failure), INT_MAX / INT_MIN on overflow.
fn parse_cxx_int(s: &str) -> i32 {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r') {
        i += 1;
    }
    let neg = i < b.len() && b[i] == b'-';
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        i += 1;
    }
    let st = i;
    let mut v: i128 = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        v = (v * 10 + (b[i] - b'0') as i128).min(1 << 70);
        i += 1;
    }
    if i == st {
        return 0;
    }
    let v = if neg { -v } else { v };
    v.clamp(i32::MIN as i128, i32::MAX as i128) as i32
}

/// libc++ `istream >> double`: accepted characters are collected ("0-9a-fA-FxX+-pPiInN" and a single dot;
/// the sign only at the start or after an exponent), then the whole thing is parsed with strtod; 0 if it cannot all be parsed.
fn parse_cxx_double(s: &str) -> f64 {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r') {
        i += 1;
    }
    let mut acc = String::new();
    let mut seen_point = false;
    while i < b.len() {
        let c = b[i] as char;
        if c == '+' || c == '-' {
            let last = acc.chars().last();
            if !(acc.is_empty() || matches!(last, Some('e' | 'E' | 'p' | 'P'))) {
                break;
            }
        } else if c == '.' {
            if seen_point {
                break;
            }
            seen_point = true;
        } else if !(c.is_ascii_hexdigit() || "xXpPiInN".contains(c)) {
            break;
        }
        acc.push(c);
        i += 1;
    }
    if acc.is_empty() {
        return 0.0;
    }
    acc.parse::<f64>().unwrap_or(0.0)
}

/// printf("%g") (precision 6) — `std::ostream << double` in the classic locale.
pub fn fmt_g(v: f64) -> String {
    if v.is_nan() {
        return if v.is_sign_negative() {
            "-nan".into()
        } else {
            "nan".into()
        };
    }
    if v.is_infinite() {
        return if v < 0.0 { "-inf".into() } else { "inf".into() };
    }
    if v == 0.0 {
        return if v.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    let e = format!("{:.5e}", v);
    let (mant, exp) = e.split_once('e').unwrap();
    let x: i32 = exp.parse().unwrap();
    let strip = |s: String| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        }
    };
    if (-4..6).contains(&x) {
        strip(format!("{:.*}", (5 - x) as usize, v))
    } else {
        let m = strip(mant.to_string());
        format!("{m}e{}{:02}", if x < 0 { '-' } else { '+' }, x.abs())
    }
}

// ---------------------------------------------------------------- engine setup
/// The counterpart of LSTMRecognizer::Load + Dict::LoadLSTM with `.traineddata` + the language's parameters:
/// if `lstm_use_matrix` is off there is no dictionary; `user_words_*` / `user_patterns_*` (system dawgs always).
/// `lang_prefix`: Tesseract `language_data_path_prefix` (`<datadir>/<lang>.`), for `*_suffix`.
/// Returns: engine + the warnings Tesseract would write (e.g. `"Error: failed to load <file>"`).
pub fn load_engine(bytes: &[u8], lang_prefix: &str, p: &Params) -> Result<(Engine, Vec<String>)> {
    let mut e = Engine::from_bytes_raw(bytes, None)?;
    if !p.bool("lstm_use_matrix") {
        e.model.dict = None;
        return Ok((e, vec![]));
    }
    // Dict::LoadLSTM messages (skipped corrupt dawgs) come before the user dictionary messages
    let mut warn = e.model.dict_warnings.clone();
    let (wp, pp) = p.user_dict_paths(lang_prefix);
    let mut user = UserDicts::default();
    let rd = |path: &Option<PathBuf>, warn: &mut Vec<String>| -> Option<Vec<u8>> {
        let path = path.as_ref()?;
        match std::fs::read(path) {
            Ok(b) => Some(b),
            Err(_) => {
                warn.push(format!("Error: failed to load {}", path.display()));
                None
            }
        }
    };
    user.words = rd(&wp, &mut warn);
    user.patterns = rd(&pp, &mut warn);
    if !user.is_empty() {
        let comps = split_traineddata(bytes).map_err(Error::Model)?;
        let (d, err) = Dict::load_selected_lenient(
            &comps,
            &e.model.unicharset,
            &user,
            DawgSelection::default(),
        );
        if let Some(err) = err {
            warn.push(format!("Error: failed to load user dictionary ({err})"));
        }
        e.model.dict = d;
    }
    Ok((e, warn))
}

/// Dictionary/encoding view of the LSTM unicharset (`lstm-unicharset` component; from the model in the old format).
pub fn lstm_unicharset_ext(bytes: &[u8], e: &Engine) -> Result<UnicharsetExt> {
    let comps = split_traineddata(bytes).map_err(Error::Model)?;
    if let Some(u) = comps
        .get(TESSDATA_LSTM_UNICHARSET)
        .and_then(|c| c.as_deref())
    {
        return UnicharsetExt::parse(u).map_err(Error::Model);
    }
    // embedded unicharset: representations only (without features)
    let us = &e.model.unicharset;
    let mut t = format!("{}\n", us.len());
    for s in &us.s {
        t.push_str(if s == " " { "NULL" } else { s });
        t.push_str(" 0\n");
    }
    UnicharsetExt::parse(t.as_bytes()).map_err(Error::Model)
}

/// Tesseract::SetBlackAndWhitelist: `tessedit_char_blacklist` / `whitelist` / `unblacklist` (the MAIN language's
/// values, for all languages) are applied to the `enabled` flags of the LSTM unicharset; RecodeBeamSearch skips
/// disabled unichars in the final code. `us`: [`lstm_unicharset_ext`].
pub fn apply_charset_filter(e: &mut Engine, us: &UnicharsetExt, main: &Params) {
    let (b, w, u) = (
        main.str("tessedit_char_blacklist"),
        main.str("tessedit_char_whitelist"),
        main.str("tessedit_char_unblacklist"),
    );
    if b.is_empty() && w.is_empty() {
        e.recoder.set_enabled(None);
        return;
    }
    let mut m = us.black_and_whitelist_mask(b, w, u);
    m.resize(e.model.unicharset.len(), w.is_empty());
    e.recoder.set_enabled(Some(m));
}

/// Parameter setup for a single language (Tesseract::init_tesseract_lang_data order): defaults (+ the global
/// values in `globals`) -> `tessedit_ocr_engine_mode` according to the components (when OEM_DEFAULT: 1 if only LSTM
/// exists, 2 if legacy exists too) -> traineddata `config` component -> config files -> `-c name=value` ->
/// `tessedit_write_params_to_file`. Returns: parameters + warnings.
pub fn lang_params(
    bytes: &[u8],
    globals: Option<&Params>,
    datadir: Option<&Path>,
    configs: &[String],
    vars: &[(String, String)],
) -> (Params, Vec<String>) {
    let mut p = Params::default();
    if let Some(g) = globals {
        p.copy_globals_from(g);
    }
    let mut warn = vec![];
    if let Ok(comps) = split_traineddata(bytes) {
        let has = |i: usize| comps.get(i).is_some_and(|c| c.is_some());
        // IsLSTMAvailable / IsBaseAvailable (TESSDATA_UNICHARSET = 1, TESSDATA_INTTEMP = 3)
        let oem = if !has(crate::model::TESSDATA_LSTM) {
            0
        } else if !(has(1) && has(3)) {
            1
        } else {
            2
        };
        p.set("tessedit_ocr_engine_mode", &oem.to_string());
        if let Some(cfg) = comps.get(TESSDATA_LANG_CONFIG).and_then(|c| c.as_deref()) {
            for n in p.read_config(cfg, Constraint::None) {
                warn.push(format!("Warning: Parameter not found: {n}"));
            }
        }
    }
    for c in configs {
        warn.extend(p.read_config_file(datadir, c, Constraint::None));
    }
    for (k, v) in vars {
        if !p.set(k, v) {
            warn.push(format!("Warning: The parameter '{k}' was not found."));
        }
    }
    (p, warn)
}

// ---------------------------------------------------------------- text output
/// `preserve_interword_spaces` (ResultIterator::IterateAndAppendUTF8TextlineText): the number of spaces to write
/// before a word. When off, the first word of the line gets 0, the others 1. When on, `WERD::space()`: for the words
/// produced by the LSTM it is `leading_space` (0/1); but if it is the FIRST word of a recognition unit (e.g. a PSM 7 unit), per
/// `PAGE_RES_IT::ReplaceCurrentWord` it takes the space count of the unit's word (in the layout analysis) —
/// if it is at the start of a line (`W_BOL`) it keeps its own value. `units`: (the unit's space count, whether it is at line start, the words).
pub fn interword_spaces(preserve: bool, units: &[(u8, bool, &[Word])]) -> Vec<u32> {
    let mut out = vec![];
    for &(blanks, bol, words) in units {
        for (i, w) in words.iter().enumerate() {
            let n = if !preserve {
                (!out.is_empty()) as u32
            } else if i == 0 && !bol {
                blanks as u32
            } else {
                w.leading_space as u32
            };
            out.push(n);
        }
    }
    out
}

/// The text of a line: the words are joined with [`interword_spaces`] (no end-of-line is appended).
pub fn line_text(preserve: bool, units: &[(u8, bool, &[Word])]) -> String {
    let sp = interword_spaces(preserve, units);
    let mut s = String::new();
    for (w, n) in units.iter().flat_map(|u| u.2.iter()).zip(sp) {
        for _ in 0..n {
            s.push(' ');
        }
        s.push_str(&w.text);
    }
    s
}
