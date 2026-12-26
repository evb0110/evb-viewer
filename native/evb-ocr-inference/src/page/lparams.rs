// Modified by EVB Viewer for in-memory page inference. See ../README.md.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/textord.cpp, src/ccmain/tesseractclass.cpp,
// src/textord/tabvector.cpp, src/textord/wordseg.cpp and related files listed in NOTICE
//   (C) Copyright 2009, Google Inc.
//   (C) Copyright 2008, Google Inc.
//   (C) Copyright 1992, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Page layout parameters that the language configuration can change (Tesseract `Textord` members and
//! `pageseg_/ocr_devanagari_split_strategy`, `textord_use_cjk_fp_model`, `edges_*`, `textord_noise_*`,
//! `textord_tabfind_*`/`textord_tabvector_*` ...): all page layout parameters that the embedded
//! configurations of the tessdata_best/fast models change (Devanagari, ara, ben, chi_*, jpn*). The rest are constant.
//! Global parameters are read from the main language's `Params`.

use crate::params::Params;

/// Page layout parameters. `Default` = Tesseract defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutParams {
    pub textord_words_default_minspace: f64,
    pub textord_words_min_minspace: f64,
    pub tosp_fuzzy_space_factor: f64,
    pub tosp_min_sane_kn_sp: f64,
    pub tosp_kern_gap_factor1: f64,
    pub tosp_kern_gap_factor2: f64,
    /// `tosp_old_to_method`
    pub tosp_old_to_method: bool,
    /// `tosp_old_to_constrain_sp_kn`
    pub tosp_old_to_constrain_sp_kn: bool,
    /// `tosp_old_sp_kn_th_factor`
    pub tosp_old_sp_kn_th_factor: f64,
    /// `tosp_only_small_gaps_for_kern`
    pub tosp_only_small_gaps_for_kern: bool,
    /// `tosp_use_pre_chopping`
    pub tosp_use_pre_chopping: bool,
    /// `pageseg_devanagari_split_strategy` (0: none, 1: least, 2: most); with multiple languages the largest of all
    /// (`Tesseract::PrepareForPageseg`)
    pub pageseg_devanagari_split_strategy: i32,
    /// The main language's own `pageseg_devanagari_split_strategy` value: `splitting` in `SegmentPage`
    /// (hence `use_box_bottoms`) uses only this
    pub main_pageseg_devanagari_split_strategy: i32,
    /// `ocr_devanagari_split_strategy` (largest across languages; `PrepareForTessOCR`)
    pub ocr_devanagari_split_strategy: i32,
    /// `textord_use_cjk_fp_model` (`use_box_bottoms`, `ColumnFinder` cjk_script, `compute_fixed_pitch_cjk`)
    pub textord_use_cjk_fp_model: bool,
    /// `edges_*` (edgblob.cpp; global)
    pub edges: super::outline::EdgeParams,
    /// `tosp_force_wordbreak_on_punct`
    pub tosp_force_wordbreak_on_punct: bool,
    /// `textord_force_make_prop_words` (global)
    pub textord_force_make_prop_words: bool,
    /// `textord_single_height_mode`
    pub textord_single_height_mode: bool,
    /// `textord_max_noise_size`
    pub textord_max_noise_size: i32,
    /// `textord_noise_sizelimit`
    pub textord_noise_sizelimit: f64,
    /// `textord_noise_normratio`
    pub textord_noise_normratio: f64,
    /// `textord_noise_rowratio`
    pub textord_noise_rowratio: f64,
    /// `textord_noise_syfract`
    pub textord_noise_syfract: f64,
    /// `textord_noise_rejwords`
    pub textord_noise_rejwords: bool,
    /// `textord_no_rejects`
    pub textord_no_rejects: bool,
    /// `textord_tabfind_vertical_text_ratio`
    pub textord_tabfind_vertical_text_ratio: f64,
    /// `textord_tabfind_aligned_gap_fraction`
    pub textord_tabfind_aligned_gap_fraction: f64,
    /// `textord_tabvector_vertical_gap_fraction` (global)
    pub textord_tabvector_vertical_gap_fraction: f64,
    /// `textord_tabvector_vertical_box_ratio` (global)
    pub textord_tabvector_vertical_box_ratio: f64,
    /// The `tprintf` messages Tesseract writes during layout analysis (resolution estimate, "Empty page!!")
    /// are appended here; `None` = silent (library default).
    pub messages: Option<Messages>,
}

/// `tprintf` message collector. Should be written only from code paths that are sequential in Tesseract
/// (the sequential part of AutoPageSeg): a write moved to parallel partitions breaks the order.
#[derive(Clone, Debug, Default)]
pub struct Messages(pub std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl Messages {
    pub fn push(&self, m: impl Into<String>) {
        if let Ok(mut v) = self.0.lock() {
            v.push(m.into());
        }
    }
    /// Takes the accumulated messages (in order).
    pub fn take(&self) -> Vec<String> {
        self.0
            .lock()
            .map(|mut v| std::mem::take(&mut *v))
            .unwrap_or_default()
    }
}

/// Does not affect parameter comparison.
impl PartialEq for Messages {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl LayoutParams {
    /// `tprintf` (if there is a collector).
    pub fn tprintf(&self, m: impl Into<String>) {
        if let Some(s) = &self.messages {
            s.push(m);
        }
    }
}

impl Default for LayoutParams {
    fn default() -> Self {
        LayoutParams {
            textord_words_default_minspace: 0.6,
            textord_words_min_minspace: 0.3,
            tosp_fuzzy_space_factor: 0.6,
            tosp_min_sane_kn_sp: 1.5,
            tosp_kern_gap_factor1: 2.0,
            tosp_kern_gap_factor2: 1.3,
            tosp_old_to_method: false,
            tosp_old_to_constrain_sp_kn: false,
            tosp_old_sp_kn_th_factor: 2.0,
            tosp_only_small_gaps_for_kern: false,
            tosp_use_pre_chopping: false,
            pageseg_devanagari_split_strategy: 0,
            main_pageseg_devanagari_split_strategy: 0,
            ocr_devanagari_split_strategy: 0,
            textord_use_cjk_fp_model: false,
            edges: super::outline::EdgeParams::default(),
            tosp_force_wordbreak_on_punct: false,
            textord_force_make_prop_words: false,
            textord_single_height_mode: false,
            textord_max_noise_size: 7,
            textord_noise_sizelimit: 0.5,
            textord_noise_normratio: 2.0,
            textord_noise_rowratio: 6.0,
            textord_noise_syfract: 0.2,
            textord_noise_rejwords: true,
            textord_no_rejects: false,
            textord_tabfind_vertical_text_ratio: 0.5,
            textord_tabfind_aligned_gap_fraction: 0.75,
            textord_tabvector_vertical_gap_fraction: 0.5,
            textord_tabvector_vertical_box_ratio: 0.5,
            messages: None,
        }
    }
}

impl LayoutParams {
    /// From a single language's parameters.
    pub fn from_params(p: &Params) -> LayoutParams {
        LayoutParams {
            textord_words_default_minspace: p.double("textord_words_default_minspace"),
            textord_words_min_minspace: p.double("textord_words_min_minspace"),
            tosp_fuzzy_space_factor: p.double("tosp_fuzzy_space_factor"),
            tosp_min_sane_kn_sp: p.double("tosp_min_sane_kn_sp"),
            tosp_kern_gap_factor1: p.double("tosp_kern_gap_factor1"),
            tosp_kern_gap_factor2: p.double("tosp_kern_gap_factor2"),
            tosp_old_to_method: p.bool("tosp_old_to_method"),
            tosp_old_to_constrain_sp_kn: p.bool("tosp_old_to_constrain_sp_kn"),
            tosp_old_sp_kn_th_factor: p.double("tosp_old_sp_kn_th_factor"),
            tosp_only_small_gaps_for_kern: p.bool("tosp_only_small_gaps_for_kern"),
            tosp_use_pre_chopping: p.bool("tosp_use_pre_chopping"),
            pageseg_devanagari_split_strategy: p.int("pageseg_devanagari_split_strategy"),
            main_pageseg_devanagari_split_strategy: p.int("pageseg_devanagari_split_strategy"),
            ocr_devanagari_split_strategy: p.int("ocr_devanagari_split_strategy"),
            textord_use_cjk_fp_model: p.bool("textord_use_cjk_fp_model"),
            edges: super::outline::EdgeParams {
                use_new_outline_complexity: p.bool("edges_use_new_outline_complexity"),
                children_fix: p.bool("edges_children_fix"),
                max_children_per_outline: p.int("edges_max_children_per_outline"),
                max_children_layers: p.int("edges_max_children_layers"),
                children_count_limit: p.int("edges_children_count_limit"),
            },
            tosp_force_wordbreak_on_punct: p.bool("tosp_force_wordbreak_on_punct"),
            textord_force_make_prop_words: p.bool("textord_force_make_prop_words"),
            textord_single_height_mode: p.bool("textord_single_height_mode"),
            textord_max_noise_size: p.int("textord_max_noise_size"),
            textord_noise_sizelimit: p.double("textord_noise_sizelimit"),
            textord_noise_normratio: p.double("textord_noise_normratio"),
            textord_noise_rowratio: p.double("textord_noise_rowratio"),
            textord_noise_syfract: p.double("textord_noise_syfract"),
            textord_noise_rejwords: p.bool("textord_noise_rejwords"),
            textord_no_rejects: p.bool("textord_no_rejects"),
            textord_tabfind_vertical_text_ratio: p.double("textord_tabfind_vertical_text_ratio"),
            textord_tabfind_aligned_gap_fraction: p.double("textord_tabfind_aligned_gap_fraction"),
            textord_tabvector_vertical_gap_fraction: p
                .double("textord_tabvector_vertical_gap_fraction"),
            textord_tabvector_vertical_box_ratio: p.double("textord_tabvector_vertical_box_ratio"),
            messages: None,
        }
    }

    /// Main language's parameters + sub-languages' split strategies (largest)
    /// and explicit `textord_noise_rowratio` overrides (largest).
    pub fn from_langs<'a>(
        main: &Params,
        subs: impl IntoIterator<Item = &'a Params>,
    ) -> LayoutParams {
        let mut lp = LayoutParams::from_params(main);
        let default_rowratio = Self::default().textord_noise_rowratio;
        for p in subs {
            lp.pageseg_devanagari_split_strategy = lp
                .pageseg_devanagari_split_strategy
                .max(p.int("pageseg_devanagari_split_strategy"));
            lp.ocr_devanagari_split_strategy = lp
                .ocr_devanagari_split_strategy
                .max(p.int("ocr_devanagari_split_strategy"));
            let sub_rowratio = p.double("textord_noise_rowratio");
            if (sub_rowratio - default_rowratio).abs() > f64::EPSILON {
                lp.textord_noise_rowratio = lp.textord_noise_rowratio.max(sub_rowratio);
            }
        }
        lp
    }

    /// `SegmentPage`: `splitting = pageseg_devanagari_split_strategy != NO_SPLIT` (the main language's value)
    pub fn splitting(&self) -> bool {
        self.main_pageseg_devanagari_split_strategy != 0
    }

    /// `TextordPage(use_box_bottoms = splitting || cjk_mode)`
    pub fn use_box_bottoms(&self) -> bool {
        self.splitting() || self.textord_use_cjk_fp_model
    }
}
