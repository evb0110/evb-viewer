// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccmain/control.cpp, src/ccmain/tessedit.cpp
//   (C) Copyright 1992, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Multilingual recognition (`-l eng+tur`, roadmap 3.5): Tesseract's language selection in LSTM mode is bit-exact.
//!
//! Tesseract (control.cpp) processes every recognition unit (the page's WERD_RES; the line's units in PSM 7, the whole
//! image in PSM 13) separately — `classify_word_and_language`:
//! 1. It first recognizes with **the most recently successful language** (`most_recently_used_`; the main language at page start)
//!    (`RetryWithLanguage` -> `LSTMRecognizeWord` -> `SearchWords`).
//! 2. If not all of the resulting words are acceptable (`WordsAcceptable`: `Dict::AcceptableResult`),
//!    the main language (if that is not the most recently used one) and the sub-languages (in `-l` order) are tried in turn; each attempt
//!    is merged with the best words so far via `SelectBestWords`; it stops once an acceptable result
//!    is reached.
//! 3. `SelectBestWords`: the two word sequences are split into groups at the points where the word boxes (from the LSTM character bounds ->
//!    `C_BLOB::FakeBlob`) do not overlap; in each group the new result is taken if (better
//!    certainty AND better rating) or (the old group is not in the dictionary, the new group is in the dictionary AND rating <
//!    old * `classify_max_rating_ratio` AND certainty > old - `classify_max_certainty_margin`).
//! 4. If the new language gained many more words than the old one (`RetryWithLanguage` > 0), it is tried first in the next
//!    unit (order dependency: the main language is written first).
//!
//! Each word's language (`WERD_RES::tesseract`) is reported via `LangWord::lang` (0 = main language).
use crate::beam::Word;
use crate::dict::{StopperParams, TOP_CHOICE_PERM, acceptable_result, valid_word_permuter};
use crate::engine::{Engine, LinePart, Options, Session};
use crate::error::{Error, Result};
use crate::image::ImageRef;
use crate::page::recog::{LineUnit, UnitWerd};
use crate::params::{self, Params};
use crate::unichar::UnicharsetExt;
use std::path::Path;
use std::sync::Arc;

pub type UnitItem<'a> = (ImageRef<'a>, (usize, usize, usize, usize), UnitWerd);
type LangBatchOutcome = Result<(Vec<LangWord>, Option<LinePart>)>;
type BatchLangResult = Option<LangBatchOutcome>;

/// A loaded language (Tesseract instance).
pub struct Lang {
    /// language code (e.g. "eng", "script/Latin")
    pub code: String,
    pub engine: Arc<Engine>,
    /// this language's parameters (language config + config files + `-c`)
    pub params: Params,
    /// feature/encoding view of the LSTM unicharset (case_ok, whitelist)
    pub us: UnicharsetExt,
}

/// Languages loaded with `-l a+b+c`; `langs[0]` is the main language.
pub struct MultiEngine {
    pub langs: Vec<Lang>,
    /// warnings Tesseract would write during loading
    pub warnings: Vec<String>,
}

/// Tesseract::ParseLanguageString: codes separated by `+`; `~code` goes to the do-not-load list;
/// `prefix` (the part of the main language code up to the last `/`) is prepended to every code; duplicates are skipped.
pub fn parse_language_string(
    s: &str,
    prefix: &str,
    to_load: &mut Vec<String>,
    not_to_load: &mut Vec<String>,
) {
    let mut rest = s;
    while !rest.is_empty() {
        let start = rest.trim_start_matches('+');
        let (target, start) = match start.strip_prefix('~') {
            Some(r) => (&mut *not_to_load, r),
            None => (&mut *to_load, start),
        };
        let end = start.find('+').unwrap_or(start.len());
        let code = format!("{prefix}{}", &start[..end]);
        rest = &start[end..];
        if !target.contains(&code) {
            target.push(code);
        }
    }
}

impl MultiEngine {
    /// Tesseract::init_tesseract: loads the languages in order. The main language is the first one that can be loaded; the main
    /// language's (and the sub-languages') `tessedit_load_sublangs` value is added to the list. For a language that cannot be loaded a warning is written and
    /// it is skipped; if none can be loaded, an error. `configs`: config file names (`tessdata/configs/...`),
    /// `vars`: `-c name=value`. The whitelist/blacklist is applied to all languages with the main language's parameters.
    pub fn load(
        datadir: &Path,
        lang_str: &str,
        configs: &[String],
        vars: &[(String, String)],
    ) -> Result<MultiEngine> {
        Self::load_logged(datadir, lang_str, configs, vars).map_err(|(e, _)| e)
    }

    /// [`MultiEngine::load`]; on error also the messages Tesseract would have written before failing (the
    /// languages that could not be loaded, in order).
    pub fn load_logged(
        datadir: &Path,
        lang_str: &str,
        configs: &[String],
        vars: &[(String, String)],
    ) -> std::result::Result<MultiEngine, (Error, Vec<String>)> {
        let (mut to_load, mut not_to_load) = (vec![], vec![]);
        parse_language_string(lang_str, "", &mut to_load, &mut not_to_load);
        let mut langs: Vec<Lang> = vec![];
        let mut warnings = vec![];
        // GlobalParams: the global parameters shared by all languages (last writer wins)
        let mut globals = Params::default();
        if let Err(e) = load_langs(
            datadir,
            &mut to_load,
            &mut not_to_load,
            0,
            &mut globals,
            configs,
            vars,
            &mut langs,
            &mut warnings,
        ) {
            return Err((e, warnings));
        }
        if langs.is_empty() {
            return Err((
                Error::Model("Tesseract couldn't load any languages!".into()),
                warnings,
            ));
        }
        for l in &mut langs {
            l.params.copy_globals_from(&globals);
        }
        let mut m = MultiEngine { langs, warnings };
        m.apply_charset_filter();
        Ok(m)
    }

    /// From ready engines (main language first). Defaults if no parameters are given.
    pub fn from_engines(v: Vec<(String, Engine, Params, UnicharsetExt)>) -> MultiEngine {
        Self::from_shared_engines(
            v.into_iter()
                .map(|(code, engine, params, us)| (code, Arc::new(engine), params, us))
                .collect(),
        )
    }

    /// From shared immutable engines (main language first), avoiding duplicate weight/DAWG copies
    /// when multiple parameter recipes share the same model.
    pub fn from_shared_engines(
        v: Vec<(String, Arc<Engine>, Params, UnicharsetExt)>,
    ) -> MultiEngine {
        let langs = v
            .into_iter()
            .map(|(code, engine, params, us)| Lang {
                code,
                engine,
                params,
                us,
            })
            .collect();
        let mut m = MultiEngine {
            langs,
            warnings: vec![],
        };
        m.apply_charset_filter();
        m
    }

    /// Tesseract::SetBlackAndWhitelist: the main language's lists apply to all languages.
    pub fn apply_charset_filter(&mut self) {
        let main = self.langs[0].params.clone();
        if main.str("tessedit_char_blacklist").is_empty()
            && main.str("tessedit_char_whitelist").is_empty()
        {
            return;
        }
        for l in &mut self.langs {
            if let Some(engine) = Arc::get_mut(&mut l.engine) {
                params::apply_charset_filter(engine, &l.us, &main);
            }
        }
    }

    /// TessBaseAPI::SetPageSegMode: `--psm` changes ONLY the main language's `tessedit_pageseg_mode`;
    /// the sub-languages keep their own value (default 6). This affects `LSTMRecognizeWord`'s crop:
    /// in PSM 13 the main language recognizes the whole image, the sub-languages the word box (PSM 7-like).
    pub fn set_page_seg_mode(&mut self, psm: i32) {
        self.langs[0]
            .params
            .set("tessedit_pageseg_mode", &psm.to_string());
    }

    /// The main language's parameters (page layout, output, `preserve_interword_spaces` use them).
    pub fn main_params(&self) -> &Params {
        &self.langs[0].params
    }

    pub fn session(&self) -> MultiSession<'_> {
        MultiSession::new(self.langs.iter().map(LangRef::of).collect(), None)
    }
}

/// The stderr lines of a language whose model could not be loaded. If the traineddata has an LSTM component and
/// the model was rejected, Tesseract 5.5.4's lines (`Tesseract::init_tesseract_lang_data`): the condition's own
/// message (if it has one, see [`crate::model::tesseract_load_message`]), `Error: Failed to load the LSTM model
/// from <path>`, `Failed loading language '<code>'` (5.5.3 aborted on an assertion here). Otherwise a
/// tesseroxide message with the reason. An unreadable component table is reported like a missing file
/// (`TessdataManager::Init` fails: `Error opening data file <path>`).
pub(crate) fn load_failure_messages(
    bytes: &[u8],
    path: &Path,
    code: &str,
    oem: i32,
    e: &Error,
) -> Vec<String> {
    let Ok(comps) = crate::model::split_traineddata(bytes) else {
        return vec![
            format!("Error opening data file {}", path.display()),
            format!("Failed loading language '{code}'"),
        ];
    };
    let has_lstm = comps[crate::model::TESSDATA_LSTM].is_some();
    if !has_lstm {
        // init_tesseract_lang_data without an LSTM component: OEM_DEFAULT becomes OEM_TESSERACT_ONLY, an
        // explicit LSTM mode (1/2) logs that it falls back; then the legacy unicharset is required. Without
        // a loadable one the language fails with 5.5.4's line; with one Tesseract would load the legacy
        // engine, which tesseroxide does not have (its own message below).
        let legacy_us = comps[crate::model::TESSDATA_UNICHARSET]
            .is_some_and(|u| crate::unichar::UnicharsetExt::parse(u).is_ok());
        if !legacy_us {
            let mut v = vec![];
            if oem == 1 || oem == 2 {
                v.push("Error: LSTM requested, but not present!! Loading tesseract.".to_string());
            }
            v.push(format!("Error: Tesseract (legacy) engine requested, but components are not present in {}!!", path.display()));
            v.push(format!("Failed loading language '{code}'"));
            return v;
        }
    }
    match e {
        Error::Model(m) if has_lstm => {
            let mut v: Vec<String> = crate::model::tesseract_load_message(m)
                .map(str::to_string)
                .into_iter()
                .collect();
            v.push(format!(
                "Error: Failed to load the LSTM model from {}",
                path.display()
            ));
            v.push(format!("Failed loading language '{code}'"));
            v
        }
        _ => vec![format!("Failed loading language '{code}' ({e})")],
    }
}

/// Tesseract::init_tesseract loading loop: loads the languages `to_load[start..]` in order; each language's
/// `tessedit_load_sublangs` value is added to the list (the loop loads them too). An unloadable language is skipped with a warning.
#[allow(clippy::too_many_arguments)]
fn load_langs(
    datadir: &Path,
    to_load: &mut Vec<String>,
    not_to_load: &mut Vec<String>,
    start: usize,
    globals: &mut Params,
    configs: &[String],
    vars: &[(String, String)],
    langs: &mut Vec<Lang>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let mut i = start;
    while i < to_load.len() {
        let code = to_load[i].clone();
        i += 1;
        if not_to_load.contains(&code) {
            continue;
        }
        let path = datadir.join(format!("{code}.traineddata"));
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(_) => {
                warnings.push(format!("Error opening data file {}", path.display()));
                warnings.push(format!("Failed loading language '{code}'"));
                continue;
            }
        };
        let (p, w) = params::lang_params(&bytes, Some(globals), Some(datadir), configs, vars);
        warnings.extend(w);
        globals.copy_globals_from(&p);
        let prefix = format!("{}/{code}.", datadir.display()).replace("//", "/");
        let (engine, w) = match params::load_engine(&bytes, &prefix, &p) {
            Ok(x) => x,
            Err(e) => {
                warnings.extend(load_failure_messages(
                    &bytes,
                    &path,
                    &code,
                    p.int("tessedit_ocr_engine_mode"),
                    &e,
                ));
                continue;
            }
        };
        warnings.extend(w);
        let us = params::lstm_unicharset_ext(&bytes, &engine)?;
        // tessedit_load_sublangs (with the prefix of the language code)
        let pre = match code.rfind('/') {
            Some(k) => &code[..=k],
            None => "",
        };
        let sub = p.str("tessedit_load_sublangs").to_string();
        parse_language_string(&sub, pre, to_load, not_to_load);
        langs.push(Lang {
            code,
            engine: Arc::new(engine),
            params: p,
            us,
        });
    }
    Ok(())
}

/// The embedded `tessedit_load_sublangs` sub-languages of the main language loaded with a single model (`Engine::load`)
/// (the same order and recursion as Tesseract::init_tesseract; `datadir`: the model's directory). Global
/// parameters are shared with the main language; the main language's whitelist/blacklist is applied to the sub-languages. Unloadable
/// sub-languages are skipped (like Tesseract); warnings are returned.
pub(crate) fn load_sublangs(main: &mut Engine, datadir: &Path) -> Vec<String> {
    let mut warnings = vec![];
    let code = main.code.clone();
    let (mut to_load, mut not_to_load) = (vec![code.clone()], vec![]);
    let pre = match code.rfind('/') {
        Some(k) => &code[..=k],
        None => "",
    };
    let sub = main.params.str("tessedit_load_sublangs").to_string();
    if sub.is_empty() {
        return warnings;
    }
    parse_language_string(&sub, pre, &mut to_load, &mut not_to_load);
    let mut globals = Params::default();
    globals.copy_globals_from(&main.params);
    let mut langs = vec![];
    if let Err(e) = load_langs(
        datadir,
        &mut to_load,
        &mut not_to_load,
        1,
        &mut globals,
        &[],
        &[],
        &mut langs,
        &mut warnings,
    ) {
        warnings.push(e.to_string());
    }
    main.params.copy_globals_from(&globals);
    for l in &mut langs {
        l.params.copy_globals_from(&globals);
        if let Some(engine) = Arc::get_mut(&mut l.engine) {
            params::apply_charset_filter(engine, &l.us, &main.params);
        }
    }
    main.sublangs = langs;
    warnings
}

/// The language the session sees (borrowed): `MultiEngine::langs` or `Engine` + `Engine::sublangs`.
#[derive(Clone, Copy)]
pub(crate) struct LangRef<'e> {
    pub engine: &'e Engine,
    pub params: &'e Params,
    pub us: &'e UnicharsetExt,
}

impl<'e> LangRef<'e> {
    fn of(l: &'e Lang) -> Self {
        LangRef {
            engine: &l.engine,
            params: &l.params,
            us: &l.us,
        }
    }
}

/// A word recognized by a language (WERD_RES) and the values used in selection.
#[derive(Debug, Clone)]
pub struct LangWord {
    /// the recognizing language (`MultiEngine::langs` index; `WERD_RES::tesseract`)
    pub lang: usize,
    pub word: Word,
    /// left/right x of the WERD box (source image coordinate; from the LSTM character bounds)
    pub left: i32,
    pub right: i32,
    /// fake blob x range per character (left, right; InitializeWord, source image coordinate)
    pub blobs: Vec<(i32, i32)>,
    /// WERD_CHOICE::rating()
    pub rating: f32,
    /// certainty after SearchWords (min(space, cert) * 7)
    pub certainty: f32,
    /// Dict::AcceptableResult
    pub accepted: bool,
    /// recognition failed (SetupFake): no result
    pub failed: bool,
}

/// The result of one recognition unit.
#[derive(Debug, Clone)]
pub struct UnitOutput {
    /// the unit's crop box (x, y, w, h)
    pub crop: (usize, usize, usize, usize),
    /// the selected words (left to right)
    pub words: Vec<LangWord>,
    /// raw LSTM result per language (only the languages tried; `None` = not tried or not recognized)
    pub parts: Vec<Option<LinePart>>,
    /// the language to try first in the next unit (`most_recently_used_`)
    pub next_lang: usize,
    /// the unit's space count in the layout analysis (`WERD::space()`) and line start (`W_BOL`);
    /// if `recognize_unit` is called directly (1, false)
    pub blanks: u8,
    pub bol: bool,
}

#[derive(Debug, Clone)]
pub struct MultiLineOutput {
    /// words with a single space (only whitespace-only words are dropped; like `Session::recognize_line`)
    pub text: String,
    pub words: Vec<LangWord>,
    pub units: Vec<UnitOutput>,
}

impl MultiLineOutput {
    /// Line result from the unit results (text: with a single space, dropping whitespace-only words).
    pub fn from_units(units: Vec<UnitOutput>) -> MultiLineOutput {
        let words: Vec<LangWord> = units.iter().flat_map(|u| u.words.iter().cloned()).collect();
        let text = words
            .iter()
            .filter(|w| !w.word.text.trim().is_empty())
            .map(|w| w.word.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        MultiLineOutput { text, words, units }
    }
}

impl MultiLineOutput {
    /// line text with `preserve_interword_spaces` applied (see `params::line_text`); the units' layout
    /// analysis space count and line-start information ([`UnitOutput::blanks`]/`bol`) are used;
    /// only whitespace-only words are dropped.
    pub fn text_preserving(&self, preserve: bool) -> String {
        let per_unit: Vec<Vec<Word>> = self
            .units
            .iter()
            .map(|u| {
                u.words
                    .iter()
                    .filter(|w| !w.word.text.trim().is_empty())
                    .map(|w| w.word.clone())
                    .collect()
            })
            .collect();
        let units: Vec<(u8, bool, &[Word])> = per_unit
            .iter()
            .zip(&self.units)
            .map(|(v, u)| (u.blanks, u.bol, v.as_slice()))
            .collect();
        params::line_text(preserve, &units)
    }
}

/// Multilingual session per thread. The `most_recently_used_` state is carried between units; at page start
/// [`MultiSession::reset_page`] must be called (Tesseract::recog_all_words).
pub struct MultiSession<'e> {
    langs: Vec<LangRef<'e>>,
    sessions: Vec<Session<'e>>,
    most_recent: usize,
    /// For the main language (PSM, line options) (`Session::recognize_line` path: the caller's options);
    /// `None`: the main language's parameters.
    main_override: Option<(i32, Options)>,
}

/// Tesseract TBOX edge: `static_cast<int16_t>(...)` + line_box.left(), the TBOX(int16) constructor.
#[inline]
fn tbox_x(v: f32, left: usize) -> i32 {
    ((v as i16 as i32) + left as i32) as i16 as i32
}

impl<'e> MultiSession<'e> {
    pub(crate) fn new(langs: Vec<LangRef<'e>>, main_override: Option<(i32, Options)>) -> Self {
        let sessions = langs.iter().map(|l| l.engine.session()).collect();
        MultiSession {
            langs,
            sessions,
            most_recent: 0,
            main_override,
        }
    }

    /// These instead of the main language's PSM and line options (`Session::recognize_line` path).
    pub(crate) fn set_main_override(&mut self, psm: i32, opt: Options) {
        self.main_override = Some((psm, opt));
    }

    /// The language's page segmentation mode (`tessedit_pageseg_mode`)
    fn lang_psm(&self, lang: usize) -> i32 {
        match (&self.main_override, lang) {
            (Some((p, _)), 0) => *p,
            _ => self.langs[lang].params.int("tessedit_pageseg_mode"),
        }
    }

    /// The language's unit recognition options (the crop unit is already given)
    fn lang_opt(&self, lang: usize) -> Options {
        let o = match (&self.main_override, lang) {
            (Some((_, o)), 0) => o.clone(),
            _ => self.langs[lang].params.line_options(),
        };
        Options {
            tight_crop: false,
            ..o
        }
    }

    /// The languages' unicharset (`lang`: `LangWord::lang`)
    pub fn unicharset(&self, lang: usize) -> &'e UnicharsetExt {
        self.langs[lang].us
    }

    /// Page start: the first language to try is the main language.
    pub fn reset_page(&mut self) {
        self.most_recent = 0;
    }

    /// The language to try first in the next unit
    pub fn most_recent(&self) -> usize {
        self.most_recent
    }

    /// Single line (PSM 7 / 13; according to the main language's `tessedit_pageseg_mode`, see `Params::line_options`).
    /// A line counts as a page: the language order starts with the main language.
    pub fn recognize_line<'a>(&mut self, img: impl Into<ImageRef<'a>>) -> Result<MultiLineOutput> {
        let img = img.into();
        let (w, h) = (img.width(), img.height());
        if w == 0 || h == 0 {
            return Err(Error::EmptyImage { w, h });
        }
        let lim = self.lang_opt(0).max_input_pixels;
        if lim > 0 && w.saturating_mul(h) > lim {
            return Err(Error::ImageTooLarge {
                w,
                h,
                reason: format!("{} pixels > max_input_pixels {lim}", w * h),
            });
        }
        if w > i16::MAX as usize || h > i16::MAX as usize {
            return Err(Error::ImageTooLarge {
                w,
                h,
                reason: "size > 32767 for crop".into(),
            });
        }
        self.reset_page();
        let psm = self.lang_psm(0);
        // Tesseract does the layout with the main language (Devanagari split etc., the largest of all languages)
        let lp = crate::page::lparams::LayoutParams::from_langs(
            self.langs[0].params,
            self.langs[1..].iter().map(|l| l.params),
        );
        let units = if psm == 13 || psm == 8 {
            // Single word (make_single_word): all blobs; only languages whose PSM is NOT 8/13 use its box.
            let planes = img.planes();
            let refs: Vec<&crate::preprocess::Gray> = planes.iter().map(|p| p.as_ref()).collect();
            let (crop, werd) = crate::layout::single_word_unit(&refs, psm, &lp);
            vec![LineUnit {
                crop,
                blanks: 0,
                bol: true,
                werd,
            }]
        } else {
            crate::page::recog::line_units(img, 7, &lp)
        };
        let mut out = Vec::with_capacity(units.len());
        for u in &units {
            let mut o = self.recognize_unit(img, u.crop, u.werd)?;
            o.blanks = u.blanks;
            o.bol = u.bol;
            out.push(o);
        }
        Ok(MultiLineOutput::from_units(out))
    }

    /// Tesseract::classify_word_and_language (LSTM, pass 1): recognizes a WERD and makes the language selection. `crop`:
    /// the word's box after GetRectImage (baseline expansion + `kImagePadding`, cropped to the image;
    /// in the source image). If a language's own `tessedit_pageseg_mode` is 8 or 13, that language recognizes the whole image
    /// (LSTMRecognizeWord). `werd`: the WERD itself, for the languages that recognize nothing in it
    /// ([`UnitWerd::from_crop`] if only the box is known). The page code passes the units to this in reading order.
    pub fn recognize_unit(
        &mut self,
        img: ImageRef<'_>,
        crop: (usize, usize, usize, usize),
        werd: UnitWerd,
    ) -> Result<UnitOutput> {
        let n = self.langs.len();
        let mut imgs = UnitImages {
            img,
            crop,
            werd,
            tight: None,
        };
        let mut parts: Vec<Option<LinePart>> = vec![None; n];
        let mru = self.most_recent;
        let mut best: Vec<LangWord> = vec![];
        let nw = self.lang_words(mru, &mut imgs, &mut parts)?;
        self.retry_with_language(mru, nw, &mut best);
        let mut best_lang = mru;
        if !words_acceptable(&best) {
            if mru != 0 {
                let nw = self.lang_words(0, &mut imgs, &mut parts)?;
                if self.retry_with_language(0, nw, &mut best) > 0 {
                    best_lang = 0;
                }
            }
            for i in 1..n {
                if words_acceptable(&best) {
                    break;
                }
                if mru != i {
                    let nw = self.lang_words(i, &mut imgs, &mut parts)?;
                    if self.retry_with_language(i, nw, &mut best) > 0 {
                        best_lang = i;
                    }
                }
            }
        }
        self.most_recent = best_lang;
        Ok(UnitOutput {
            crop,
            words: best,
            parts,
            next_lang: best_lang,
            blanks: 1,
            bol: false,
        })
    }

    /// Recognizes several units; each in turn is identical to [`Self::recognize_unit`].
    /// Both single-language and multi-language pages forward units together via
    /// [`Session::recognize_batch_raw`], then apply the exact sequential `most_recently_used_` and
    /// `SelectBestWords` state machine over the precomputed results.
    pub fn recognize_units(&mut self, items: &[UnitItem<'_>]) -> Vec<Result<UnitOutput>> {
        self.recognize_units_with_threads(items, 1)
    }

    /// Like [`Self::recognize_units`], but parallelizes each language's independent LSTM batch
    /// across up to `threads` threads on native targets while preserving the exact sequential
    /// `most_recently_used_` and `SelectBestWords` state machine. Bit-exact with `threads == 1`.
    pub fn recognize_units_with_threads(
        &mut self,
        items: &[UnitItem<'_>],
        threads: usize,
    ) -> Vec<Result<UnitOutput>> {
        let threads = threads.max(1);
        if items.is_empty() {
            return Vec::new();
        }
        if items.len() == 1 {
            let &(img, c, werd) = &items[0];
            return vec![self.recognize_unit(img, c, werd)];
        }
        if self.langs.len() == 1 {
            let rs = self.recognize_lang_batch_with_threads(0, items, threads);
            let mut out = Vec::with_capacity(items.len());
            for (r, &(_, item_crop, _)) in rs.into_iter().zip(items) {
                out.push(r.map(|(nw, part)| {
                    let mut best = vec![];
                    self.retry_with_language(0, nw, &mut best);
                    UnitOutput {
                        crop: item_crop,
                        words: best,
                        parts: vec![part],
                        next_lang: 0,
                        blanks: 1,
                        bol: false,
                    }
                }));
            }
            self.most_recent = 0;
            return out;
        }
        let n_langs = self.langs.len();
        let n_items = items.len();
        let mut precomputed: Vec<Vec<BatchLangResult>> = (0..n_langs)
            .map(|_| (0..n_items).map(|_| None).collect())
            .collect();
        // 1) Batch all units with the primary language (0).
        for (slot, res) in precomputed[0]
            .iter_mut()
            .zip(self.recognize_lang_batch_with_threads(0, items, threads))
        {
            *slot = Some(res);
        }
        // 2) Identify units that may need sub-languages (any unit when `most_recent != 0`, or any
        //    unit not accepted by primary).
        let mut sub_indices = Vec::new();
        for (i, res) in precomputed[0].iter().enumerate() {
            let accepted = match res {
                Some(Ok((nw, _))) => words_acceptable(nw),
                _ => false,
            };
            if self.most_recent != 0 || !accepted {
                sub_indices.push(i);
            }
        }
        if !sub_indices.is_empty() {
            let sub_items: Vec<_> = sub_indices.iter().map(|&i| items[i]).collect();
            for (lang, slot_row) in precomputed.iter_mut().enumerate().skip(1) {
                let rs = self.recognize_lang_batch_with_threads(lang, &sub_items, threads);
                for (&orig_idx, res) in sub_indices.iter().zip(rs) {
                    slot_row[orig_idx] = Some(res);
                }
            }
        }
        // 3) Replay the exact sequential `most_recent` + `SelectBestWords` selection.
        //    If `most_recent` switches mid-batch to a sub-language that missed precomputation for
        //    primary-accepted units, adaptively batch-compute the remaining missing units after the
        //    first single-unit miss so sustained language switches still use batched parallel GEMM.
        let mut unbatched_misses = vec![0usize; n_langs];
        let mut out = Vec::with_capacity(n_items);
        for (idx, &(img, crop, werd)) in items.iter().enumerate() {
            let mut imgs = UnitImages {
                img,
                crop,
                werd,
                tight: None,
            };
            let mut parts: Vec<Option<LinePart>> = vec![None; n_langs];
            let mut fetch = |sess: &mut Self,
                             lang: usize,
                             imgs: &mut UnitImages<'_>,
                             parts: &mut [Option<LinePart>]|
             -> Result<Vec<LangWord>> {
                if let Some(r) = precomputed[lang][idx].take() {
                    let (nw, part) = r?;
                    parts[lang] = part;
                    return Ok(nw);
                }
                unbatched_misses[lang] += 1;
                if unbatched_misses[lang] >= 2 {
                    let missing: Vec<usize> = (idx..n_items)
                        .filter(|&j| precomputed[lang][j].is_none())
                        .collect();
                    if missing.len() >= 2 {
                        let miss_items: Vec<_> = missing.iter().map(|&j| items[j]).collect();
                        let rs = sess.recognize_lang_batch_with_threads(lang, &miss_items, threads);
                        for (&orig_idx, res) in missing.iter().zip(rs) {
                            precomputed[lang][orig_idx] = Some(res);
                        }
                        if let Some(r) = precomputed[lang][idx].take() {
                            let (nw, part) = r?;
                            parts[lang] = part;
                            return Ok(nw);
                        }
                    }
                }
                sess.lang_words(lang, imgs, parts)
            };
            let mru = self.most_recent;
            let mut best: Vec<LangWord> = vec![];
            let res: Result<UnitOutput> = (|| {
                let nw = fetch(self, mru, &mut imgs, &mut parts)?;
                self.retry_with_language(mru, nw, &mut best);
                let mut best_lang = mru;
                if !words_acceptable(&best) {
                    if mru != 0 {
                        let nw = fetch(self, 0, &mut imgs, &mut parts)?;
                        if self.retry_with_language(0, nw, &mut best) > 0 {
                            best_lang = 0;
                        }
                    }
                    for i in 1..n_langs {
                        if words_acceptable(&best) {
                            break;
                        }
                        if mru != i {
                            let nw = fetch(self, i, &mut imgs, &mut parts)?;
                            if self.retry_with_language(i, nw, &mut best) > 0 {
                                best_lang = i;
                            }
                        }
                    }
                }
                self.most_recent = best_lang;
                Ok(UnitOutput {
                    crop,
                    words: best,
                    parts,
                    next_lang: best_lang,
                    blanks: 1,
                    bol: false,
                })
            })();
            out.push(res);
        }
        out
    }

    fn recognize_lang_batch(
        &mut self,
        lang: usize,
        items: &[UnitItem<'_>],
    ) -> Vec<Result<(Vec<LangWord>, Option<LinePart>)>> {
        let opt = self.lang_opt(lang);
        let psm = self.lang_psm(lang);
        let l = self.langs[lang];
        recognize_lang_batch_with_session(l, lang, &mut self.sessions[lang], psm, &opt, items)
    }

    fn recognize_lang_batch_with_threads(
        &mut self,
        lang: usize,
        items: &[UnitItem<'_>],
        threads: usize,
    ) -> Vec<Result<(Vec<LangWord>, Option<LinePart>)>> {
        #[cfg(target_family = "wasm")]
        {
            let _ = threads;
            return self.recognize_lang_batch(lang, items);
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let workers = threads.min(items.len());
            if workers <= 1 {
                return self.recognize_lang_batch(lang, items);
            }
            let opt = self.lang_opt(lang);
            let psm = self.lang_psm(lang);
            let l = self.langs[lang];
            // Distribute units via LPT bin-packing by estimated scaled width so all workers
            // finish together and similar-width lines are batched together.
            let mut order: Vec<(usize, u64)> = items
                .iter()
                .enumerate()
                .map(|(idx, &(img, c, _))| {
                    let (w, h) = if psm == 8 || psm == 13 {
                        (img.width(), img.height())
                    } else {
                        (c.2, c.3)
                    };
                    let est = ((w as u64).saturating_mul(48) / (h as u64).max(1)).max(1);
                    (idx, est)
                })
                .collect();
            order.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let mut loads = vec![0u64; workers];
            let mut buckets: Vec<(Vec<usize>, Vec<UnitItem<'_>>)> =
                (0..workers).map(|_| (Vec::new(), Vec::new())).collect();
            for (idx, weight) in order {
                let mut best_w = 0;
                for w in 1..workers {
                    if loads[w] < loads[best_w] {
                        best_w = w;
                    }
                }
                buckets[best_w].0.push(idx);
                buckets[best_w].1.push(items[idx]);
                loads[best_w] = loads[best_w].saturating_add(weight);
            }
            let mut worker_results: Vec<Vec<LangBatchOutcome>> =
                (0..workers).map(|_| Vec::new()).collect();
            let sess0 = &mut self.sessions[lang];
            std::thread::scope(|s| {
                let (first_bucket, rest_buckets) = buckets.split_first().expect("workers > 1");
                let (first_out, rest_out) = worker_results.split_first_mut().expect("workers > 1");
                let mut handles = Vec::with_capacity(workers - 1);
                for (bucket, out_slot) in rest_buckets.iter().zip(rest_out.iter_mut()) {
                    let opt = &opt;
                    let sub_items = &bucket.1;
                    handles.push(s.spawn(move || {
                        crate::page::par::with_threads(1, || {
                            let mut sess = l.engine.session();
                            *out_slot = recognize_lang_batch_with_session(
                                l, lang, &mut sess, psm, opt, sub_items,
                            );
                        });
                    }));
                }
                crate::page::par::with_threads(1, || {
                    *first_out = recognize_lang_batch_with_session(
                        l,
                        lang,
                        sess0,
                        psm,
                        &opt,
                        &first_bucket.1,
                    );
                });
                for h in handles {
                    h.join().expect("multilang worker panicked");
                }
            });
            let mut out: Vec<BatchLangResult> = (0..items.len()).map(|_| None).collect();
            for ((indices, _), results) in buckets.into_iter().zip(worker_results) {
                for (idx, res) in indices.into_iter().zip(results) {
                    out[idx] = Some(res);
                }
            }
            out.into_iter()
                .map(|r| r.expect("all unit indices covered"))
                .collect()
        }
    }

    /// RetryWithLanguage: SelectBestWords with language `lang`'s parameters
    fn retry_with_language(
        &self,
        lang: usize,
        new: Vec<LangWord>,
        best: &mut Vec<LangWord>,
    ) -> i32 {
        let p = self.langs[lang].params;
        select_best_words(
            p.double("classify_max_rating_ratio"),
            p.double("classify_max_certainty_margin"),
            new,
            best,
        )
    }

    /// LSTMRecognizeWord + SearchWords: recognizes the unit with language `lang` and converts it to a WERD_RES list.
    fn lang_words(
        &mut self,
        lang: usize,
        imgs: &mut UnitImages<'_>,
        parts: &mut [Option<LinePart>],
    ) -> Result<Vec<LangWord>> {
        let opt = self.lang_opt(lang);
        let psm = self.lang_psm(lang);
        let (w, h) = (imgs.img.width(), imgs.img.height());
        let (crop, unit_img) = if psm == 8 || psm == 13 || imgs.crop == (0, 0, w, h) {
            ((0, 0, w, h), imgs.img)
        } else {
            let c = imgs.crop;
            let img = imgs.img;
            let p = imgs
                .tight
                .get_or_insert_with(|| img.crop_pix(c.0, c.1, c.2, c.3));
            (c, ImageRef::from(&*p))
        };
        let r = self.sessions[lang].recognize_line_raw(unit_img, &opt);
        self.lang_words_from(lang, crop, imgs.werd, r, parts)
    }

    /// The post-recognition part of [`Self::lang_words`]: a WERD_RES list from the line result.
    fn lang_words_from(
        &self,
        lang: usize,
        crop: (usize, usize, usize, usize),
        werd: UnitWerd,
        r: Result<crate::engine::LineOutput>,
        parts: &mut [Option<LinePart>],
    ) -> Result<Vec<LangWord>> {
        let (words, part) = lang_words_from_ref(self.langs[lang], lang, crop, werd, r)?;
        if let Some(p) = part {
            parts[lang] = Some(p);
        }
        Ok(words)
    }
}

fn recognize_lang_batch_with_session(
    l: LangRef<'_>,
    lang: usize,
    sess: &mut Session<'_>,
    psm: i32,
    opt: &Options,
    items: &[UnitItem<'_>],
) -> Vec<Result<(Vec<LangWord>, Option<LinePart>)>> {
    let whole = |img: &ImageRef<'_>, c: (usize, usize, usize, usize)| {
        psm == 8 || psm == 13 || c == (0, 0, img.width(), img.height())
    };
    let owned: Vec<Option<crate::netinput::Pix>> = items
        .iter()
        .map(|&(img, c, _)| (!whole(&img, c)).then(|| img.crop_pix(c.0, c.1, c.2, c.3)))
        .collect();
    let mut crops = Vec::with_capacity(items.len());
    let mut refs = Vec::with_capacity(items.len());
    for (&(img, c, _), o) in items.iter().zip(&owned) {
        match o {
            Some(p) => {
                crops.push(c);
                refs.push(ImageRef::from(p));
            }
            None => {
                crops.push((0, 0, img.width(), img.height()));
                refs.push(img);
            }
        }
    }
    let rs = sess.recognize_batch_raw(&refs, opt);
    rs.into_iter()
        .zip(crops)
        .zip(items)
        .map(|((r, crop), &(_, _, werd))| lang_words_from_ref(l, lang, crop, werd, r))
        .collect()
}

fn lang_words_from_ref(
    l: LangRef<'_>,
    lang: usize,
    crop: (usize, usize, usize, usize),
    werd: UnitWerd,
    r: Result<crate::engine::LineOutput>,
) -> Result<(Vec<LangWord>, Option<LinePart>)> {
    let r = match r {
        Ok(r) => r,
        Err(Error::ImageTooSmall { .. }) => return Ok((vec![fake_word(lang, werd)], None)),
        Err(e) => return Err(e),
    };
    let Some(mut part) = r.parts.into_iter().next() else {
        return Ok((vec![fake_word(lang, werd)], None));
    };
    part.crop = crop;
    let words = to_lang_words_ref(l, lang, &part);
    if words.is_empty() {
        // ExtractBestPathAsWords produced no word: classify_word_pass1 -> SetupFake
        return Ok((vec![fake_word(lang, werd)], Some(part)));
    }
    Ok((words, Some(part)))
}

fn to_lang_words_ref(l: LangRef<'_>, lang: usize, part: &LinePart) -> Vec<LangWord> {
    let m = &l.engine.model;
    let (cx, ch) = (part.crop.0, part.crop.3);
    // PrepareLSTMInputs: im_factor = target height / input height; scale_factor = min_width / im_factor
    let th = if m.input_height() == 0 {
        ch.min(48)
    } else {
        m.input_height()
    };
    let im_factor = th as f32 / ch as f32;
    let sf = m.x_scale_factor() as f32 / im_factor;
    let raw = &part.raw;
    let (ids, cb) = (&raw.unichar_ids, &raw.character_boundaries);
    let dict = m.dict.as_ref();
    let stopper = if dict.is_some() {
        StopperParams::default()
    } else {
        l.params.stopper()
    };
    let mut out = Vec::with_capacity(raw.words.len());
    let mut ws = 0usize;
    for w in &raw.words {
        let we = ws + w.unichar_ids.len();
        // RecodeBeamSearch::InitializeWord: fake blob per character; WERD box = union
        let (mut left, mut right) = (i16::MAX as i32, -(i16::MAX as i32));
        let mut blobs = Vec::with_capacity(we - ws);
        for i in ws..we {
            if i + 1 < cb.len() {
                let l = tbox_x((cb[i] as f32 * sf).floor(), cx);
                let r = tbox_x((cb[i + 1] as f32 * sf).ceil(), cx);
                blobs.push((l, r));
                left = left.min(l.min(r));
                right = right.max(l.max(r));
            }
        }
        let certainty = w.scaled_certainty();
        let accepted = acceptable_result(
            dict,
            &m.unicharset,
            l.us,
            &w.unichar_ids,
            certainty,
            &stopper,
        );
        out.push(LangWord {
            lang,
            word: w.clone(),
            left,
            right,
            blobs,
            rating: w.rating(),
            certainty,
            accepted,
            failed: false,
        });
        ws = we;
        if ws < ids.len() && ids[ws] == crate::beam::UNICHAR_SPACE {
            ws += 1;
        }
    }
    out
}

/// The unit's images: source + word box (+ lazy cropped copy), and its WERD
struct UnitImages<'a> {
    img: ImageRef<'a>,
    crop: (usize, usize, usize, usize),
    werd: UnitWerd,
    tight: Option<crate::netinput::Pix>,
}

/// The box of the PSM 13 single word used by the languages whose PSM is not 8/13 (LSTMRecognizeWord's baseline
/// expansion + GetRectImage padding); see [`crate::layout::raw_line_word_box`] (bit-exact with Tesseract).
pub fn raw_line_word_box(img: ImageRef<'_>) -> (usize, usize, usize, usize) {
    single_word_box(img, 13)
}

/// PSM 8 / 13 single word box (`psm`: the main language's page segmentation mode); see [`crate::layout::single_word_box`].
pub fn single_word_box(img: ImageRef<'_>, psm: i32) -> (usize, usize, usize, usize) {
    let planes = img.planes();
    let refs: Vec<&crate::preprocess::Gray> = planes.iter().map(|p| p.as_ref()).collect();
    crate::layout::single_word_box(&refs, psm)
}

/// WERD_RES::SetupFake (+ FakeClassifyWord): empty classification, tess_failed. Every blob of the WERD counts with the
/// rating 10 and the certainty -1 (BLOB_CHOICE defaults); without any blob the word is bad (WERD_CHOICE::make_bad).
fn fake_word(lang: usize, werd: UnitWerd) -> LangWord {
    let (rating, certainty) = if werd.blobs > 0 {
        (werd.blobs as f32 * 10.0, -1.0)
    } else {
        (100_000.0, -100_000.0)
    };
    let word = Word {
        text: String::new(),
        unichar_ids: vec![],
        certs: vec![],
        ratings: vec![],
        permuter: TOP_CHOICE_PERM,
        space_certainty: 0.0,
        leading_space: false,
        start_x: 0,
        end_x: 0,
        ctc_choices: vec![],
        segmented_timesteps: vec![],
        timesteps: vec![],
    };
    LangWord {
        lang,
        word,
        left: werd.left,
        right: werd.right,
        blobs: vec![],
        rating,
        certainty,
        accepted: false,
        failed: true,
    }
}

/// control.cpp WordsAcceptable
pub fn words_acceptable(words: &[LangWord]) -> bool {
    words.iter().all(|w| !w.failed && w.accepted)
}

/// control.cpp WordGap
fn word_gap(words: &[LangWord], index: usize) -> (i32, i32) {
    let (mut right, mut next_left) = (-i32::MAX, i32::MAX);
    if index < words.len() {
        right = words[index].right;
        if index + 1 < words.len() {
            next_left = words[index + 1].left;
        }
    }
    (right, next_left)
}

/// control.cpp EvaluateWordSpan: (rating, certainty, bad, valid_permuter)
fn evaluate_word_span(words: &[LangWord], first: usize, end: usize) -> (f32, f32, bool, bool) {
    let (mut rating, mut certainty, mut bad, mut valid) = (0.0f32, 0.0f32, false, true);
    if end <= first {
        bad = true;
        valid = false;
    }
    for w in words.iter().take(end).skip(first) {
        rating += w.rating;
        certainty = certainty.min(w.certainty);
        if !valid_word_permuter(w.word.permuter, false) {
            valid = false;
        }
    }
    (rating, certainty, bad, valid)
}

/// control.cpp SelectBestWords. All `new` words are consumed; returns: the number of new words used -
/// the number of old words kept.
pub fn select_best_words(
    rating_ratio: f64,
    certainty_margin: f64,
    new: Vec<LangWord>,
    best: &mut Vec<LangWord>,
) -> i32 {
    let old = std::mem::take(best);
    let (nb, nn) = (old.len(), new.len());
    let mut out = vec![];
    let (mut b, mut n) = (0usize, 0usize);
    let (mut num_best, mut num_new) = (0i32, 0i32);
    while b < nb || n < nn {
        let (start_b, start_n) = (b, n);
        while b < nb || n < nn {
            let (b_right, next_b_left) = word_gap(&old, b);
            let (n_right, next_n_left) = word_gap(&new, n);
            if b_right.max(n_right) < next_b_left.min(next_n_left) {
                break;
            }
            if (b_right < n_right && b < nb) || n == nn {
                b += 1;
            } else {
                n += 1;
            }
        }
        let end_b = if b < nb { b + 1 } else { b };
        let end_n = if n < nn { n + 1 } else { n };
        let (b_rating, b_cert, b_bad, b_valid) = evaluate_word_span(&old, start_b, end_b);
        let (n_rating, n_cert, n_bad, n_valid) = evaluate_word_span(&new, start_n, end_n);
        if !n_bad
            && (b_bad
                || (n_cert > b_cert && n_rating < b_rating)
                || (!b_valid
                    && n_valid
                    && (n_rating as f64) < b_rating as f64 * rating_ratio
                    && n_cert as f64 > b_cert as f64 - certainty_margin))
        {
            out.extend(new[start_n..end_n.min(nn)].iter().cloned());
            num_new += (end_n - start_n) as i32;
        } else if !b_bad {
            out.extend(old[start_b..end_b.min(nb)].iter().cloned());
            num_best += (end_b - start_b) as i32;
        }
        b = end_b;
        n = end_n;
    }
    *best = out;
    num_new - num_best
}
