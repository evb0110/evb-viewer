//! Per-page CPU recognition pipeline using `evb-ocr`, `evb-ocr-policy`,
//! `evb-ml`, and `evb-scan-cleanup`. Runs purely on owned page rasters and
//! shared immutable model/recognizer caches (`Send + Sync`, zero `Host` I/O).
use super::{
    preprocess::preprocess_raster, raster::OcrRaster, OcrCheckpoint, OcrCheckpointWord,
    OcrDiagnostic, OcrDiagnosticCode, OcrDiagnosticSeverity, OcrPreprocessingMode,
    OcrQualityProfile, CHECKPOINT_VERSION,
};
use evb_ocr::{Model, Options as RecognizerOptions, Quality, Recognizer};
use evb_ocr_policy::{
    early,
    fusion::{self, Reading},
    layer,
    layout::{self, Layout},
    raster,
    recognition::{self, Options as PolicyOptions},
    selection, sideways, syriac,
    tables::{self, Assignment},
    Edits, Page, Script,
};
use evb_pdf_page_ops::ocr_job::{validate_layer_json, PreparedOcrPageRaster};
use evb_scan_cleanup::deskew::DeskewResult;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
};
use unicode_normalization::UnicodeNormalization;

const MAX_CACHED_RECOGNIZERS: usize = 12;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RecognizerKey {
    models: Vec<String>,
    dpi: i32,
    psm: i32,
    quality: u8,
    characters: bool,
}

/// Thread-safe cache of parsed `evb_ocr::Model` (`Arc<Engine>`) instances,
/// lightweight `Recognizer` recipes sharing those models, fusion lexicons, and
/// lazily-loaded early-print dictionaries. Raw `.traineddata` buffers are never
/// retained after parsing.
pub(crate) struct ModelStore {
    cancel_flag: Option<Arc<AtomicBool>>,
    available_inputs: HashMap<String, usize>,
    models: RwLock<HashMap<String, Option<Model>>>,
    recognizers: RwLock<HashMap<RecognizerKey, Arc<Recognizer>>>,
    lexicons: RwLock<HashMap<String, Option<Arc<HashSet<String>>>>>,
    early_word_lists: RwLock<HashMap<String, Option<Vec<String>>>>,
    early_dicts: RwLock<HashMap<Vec<String>, Arc<early::Dictionary>>>,
}

impl ModelStore {
    pub(crate) fn new(
        available_inputs: HashMap<String, usize>,
        cancel_flag: Option<Arc<AtomicBool>>,
    ) -> Self {
        Self {
            cancel_flag,
            available_inputs,
            models: RwLock::new(HashMap::new()),
            recognizers: RwLock::new(HashMap::new()),
            lexicons: RwLock::new(HashMap::new()),
            early_word_lists: RwLock::new(HashMap::new()),
            early_dicts: RwLock::new(HashMap::new()),
        }
    }

    pub(crate) fn input_index(&self, code: &str) -> Option<usize> {
        self.available_inputs.get(code).copied()
    }

    pub(crate) fn has_model_entry(&self, code: &str) -> bool {
        self.models
            .read()
            .expect("model lock poisoned")
            .contains_key(code)
    }

    pub(crate) fn insert_model(
        &self,
        code: String,
        model: Option<Model>,
        lexicon: Option<Option<Arc<HashSet<String>>>>,
    ) {
        self.models
            .write()
            .expect("model lock poisoned")
            .insert(code.clone(), model);
        if let Some(lex) = lexicon {
            self.lexicons
                .write()
                .expect("lexicon lock poisoned")
                .insert(code, lex);
        }
    }

    pub(crate) fn has_early_word_list(&self, code: &str) -> bool {
        self.early_word_lists
            .read()
            .expect("early word list lock poisoned")
            .contains_key(code)
    }

    pub(crate) fn insert_early_word_list(&self, code: String, words: Option<Vec<String>>) {
        self.early_word_lists
            .write()
            .expect("early word list lock poisoned")
            .insert(code, words);
    }

    fn model_clone(&self, code: &str) -> Result<Model, String> {
        self.models
            .read()
            .expect("model lock poisoned")
            .get(code)
            .and_then(|entry| entry.as_ref())
            .cloned()
            .ok_or_else(|| format!("OCR model '{code}' is not available in job inputs"))
    }

    fn recognizer_for(
        &self,
        languages: &[String],
        ordered_models: &[String],
        dpi: f64,
        options: &PolicyOptions,
        quality: OcrQualityProfile,
        characters: bool,
    ) -> Result<Arc<Recognizer>, String> {
        let recipe = recognition::recipe(languages, dpi, options, characters)?;
        let dpi_i32 = (recipe.runtime.dpi.round() as i32).clamp(1, 10_000);
        let psm_i32 = i32::from(recipe.runtime.psm.unwrap_or(3));
        let ocr_quality = match quality {
            OcrQualityProfile::Balanced => Quality::Balanced,
            OcrQualityProfile::Accurate => Quality::Accurate,
            OcrQualityProfile::PoorScan => Quality::PoorScan,
        };
        let key = RecognizerKey {
            models: ordered_models.to_vec(),
            dpi: dpi_i32,
            psm: psm_i32,
            quality: match ocr_quality {
                Quality::Balanced => 0,
                Quality::Accurate => 1,
                Quality::PoorScan => 2,
            },
            characters,
        };
        if let Some(existing) = self
            .recognizers
            .read()
            .expect("recognizer lock poisoned")
            .get(&key)
            .cloned()
        {
            return Ok(existing);
        }

        let mut loaded = Vec::with_capacity(ordered_models.len());
        for code in ordered_models {
            loaded.push(self.model_clone(code)?);
        }
        let recognizer = Recognizer::new(
            loaded,
            RecognizerOptions {
                dpi: dpi_i32,
                psm: psm_i32,
                quality: ocr_quality,
                characters,
            },
        )?;
        let recognizer = Arc::new(recognizer.stopped_by(self.cancel_flag.clone()));
        let mut cache = self.recognizers.write().expect("recognizer lock poisoned");
        if cache.len() >= MAX_CACHED_RECOGNIZERS {
            cache.clear();
        }
        Ok(cache.entry(key).or_insert(recognizer).clone())
    }

    fn is_cancelled(&self) -> bool {
        let flag = self.cancel_flag.as_ref();
        flag.is_some_and(|flag| flag.load(Ordering::Relaxed))
    }

    fn model_lexicon(&self, code: &str) -> Option<Arc<HashSet<String>>> {
        self.lexicons
            .read()
            .expect("lexicon lock poisoned")
            .get(code)
            .cloned()
            .flatten()
    }

    /// Union of all model dictionaries in this pass, absent if any model lacks
    /// an eligible dictionary.
    fn pass_lexicon(&self, models: &[String]) -> Option<Arc<HashSet<String>>> {
        if models.is_empty() {
            return None;
        }
        if let [single] = models {
            return self.model_lexicon(single);
        }
        let mut sets = Vec::with_capacity(models.len());
        for code in models {
            sets.push(self.model_lexicon(code)?);
        }
        let mut union = HashSet::new();
        for set in sets {
            union.extend(set.iter().cloned());
        }
        Some(Arc::new(union))
    }

    fn early_print_ready(&self, languages: &[String]) -> bool {
        if self.input_index("ita_old").is_some() && !self.has_model_entry("ita_old") {
            return false;
        }
        let single_fra = languages.len() == 1 && languages[0] == "fra";
        if !single_fra && self.input_index("fra").is_some() && !self.has_model_entry("fra") {
            return false;
        }
        let mut key: Vec<String> = languages.to_vec();
        key.sort();
        key.dedup();
        if self
            .early_dicts
            .read()
            .expect("early-print dict lock poisoned")
            .contains_key(&key)
        {
            return true;
        }
        for code in &key {
            let model_code = if code == "lat" {
                "lat_dictionary"
            } else {
                code.as_str()
            };
            if self.input_index(model_code).is_some() && !self.has_early_word_list(model_code) {
                return false;
            }
        }
        true
    }

    fn early_print_dictionary(
        &self,
        languages: &[String],
    ) -> Result<Arc<early::Dictionary>, String> {
        let mut key: Vec<String> = languages.to_vec();
        key.sort();
        key.dedup();
        if let Some(existing) = self
            .early_dicts
            .read()
            .expect("early-print dict lock poisoned")
            .get(&key)
            .cloned()
        {
            return Ok(existing);
        }
        let mut words = Vec::new();
        for code in &key {
            let model_code = if code == "lat" {
                "lat_dictionary"
            } else {
                code.as_str()
            };
            let list = self
                .early_word_lists
                .read()
                .expect("early word list lock poisoned")
                .get(model_code)
                .cloned()
                .ok_or_else(|| {
                    format!("OCR model '{model_code}' is not available in job inputs")
                })?;
            if let Some(list) = list {
                words.extend(list);
            }
        }
        let is_latin = key.iter().any(|c| c == "lat");
        let dict = Arc::new(early::dictionary(words, is_latin));
        let mut cache = self
            .early_dicts
            .write()
            .expect("early-print dict lock poisoned");
        Ok(cache.entry(key).or_insert(dict).clone())
    }
}

pub(crate) struct PageRecognizeConfig {
    pub(crate) quality: OcrQualityProfile,
    pub(crate) preprocessing_mode: Option<OcrPreprocessingMode>,
    pub(crate) policy_options: PolicyOptions,
}

pub(crate) struct EarlyPrintResume {
    pub(crate) active_raster: OcrRaster,
    pub(crate) pages: Vec<Page>,
    pub(crate) dpi: f64,
    pub(crate) page_diagnostics: Vec<OcrDiagnostic>,
    pub(crate) languages: Vec<String>,
    pub(crate) ordered_models: Vec<String>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct InheritedGeometry {
    pub(crate) turn: Option<u16>,
    /// Total clockwise non-quarter-turn skew already applied (including any
    /// `Clean` preprocessing skew) so upsample retries subtract whatever skew
    /// `Clean` applies at the higher DPI instead of double-rotating.
    pub(crate) skew_degrees: Option<f64>,
}

struct PassesReading {
    pages: Vec<Page>,
    syriac_page: Option<Page>,
}

struct ResolvedGeometry {
    active_raster: OcrRaster,
    active_dpi: f64,
    reading: PassesReading,
    detected_turn: Option<u16>,
    detected_skew_degrees: Option<f64>,
}

fn affine_skew_degrees(inverse: Option<evb_ocr_policy::Affine>) -> f64 {
    inverse.map_or(0.0, |[a, b, ..]| b.atan2(a).to_degrees())
}

fn remaining_inherited_skew(
    inherited_total_skew: Option<f64>,
    prior_clean_skew: f64,
) -> Option<f64> {
    let total_skew = inherited_total_skew?;
    let remaining = total_skew - prior_clean_skew;
    (remaining.abs() >= 0.25).then_some(remaining)
}

fn read_all_passes(
    raster: &OcrRaster,
    plan: &recognition::Plan,
    dpi: f64,
    config: &PageRecognizeConfig,
    models: &ModelStore,
    page_threads: usize,
) -> Result<PassesReading, String> {
    let is_syriac_latin =
        plan.passes.len() == 2 && plan.passes.iter().any(|p| p.script == Script::Latin);
    let mut pass_pages: Vec<Vec<Page>> = Vec::with_capacity(plan.passes.len());
    for pass in &plan.passes {
        if models.is_cancelled() {
            return Err("the job was cancelled".into());
        }
        let recognizer = models.recognizer_for(
            &pass.languages,
            &pass.models,
            dpi,
            &config.policy_options,
            config.quality,
            false,
        )?;
        let reading =
            recognizer.recognize_page_borrowed_with_threads(raster.as_ocr_image(), page_threads)?;
        pass_pages.push(vec![reading.page]);
    }
    if plan.passes.len() == 1 {
        Ok(PassesReading {
            pages: pass_pages.into_iter().next().unwrap_or_default(),
            syriac_page: None,
        })
    } else {
        let syriac_page = is_syriac_latin
            .then(|| {
                plan.passes
                    .iter()
                    .zip(&pass_pages)
                    .find(|(pass, _)| pass.script == Script::Syriac)
                    .and_then(|(_, pages)| pages.first().cloned())
            })
            .flatten();
        let readings: Vec<Reading> = plan
            .passes
            .iter()
            .zip(pass_pages)
            .map(|(pass, pages)| Reading {
                script: pass.script,
                languages: pass.languages.clone(),
                pages,
                lexicon: models.pass_lexicon(&pass.models),
            })
            .collect();
        Ok(PassesReading {
            pages: fusion::fuse(&readings),
            syriac_page,
        })
    }
}

/// Resolves page turn and tilt with at most two full-page readings total.
/// Checks tilt before upright/180° fallback so turned+tilted pages keep their
/// quarter-turn and straight upside-down or falsely-turned pages still fall
/// back when no tilt is found.
#[allow(clippy::too_many_arguments)]
fn resolve_page_geometry(
    rendered_raster: OcrRaster,
    initial_turn: Option<u16>,
    mut rotated_raster: Option<OcrRaster>,
    initial_dpi: f64,
    allow_orientation_retry: bool,
    allow_upside_down_retry: bool,
    allow_skew_retry: bool,
    is_cancelled: &impl Fn() -> bool,
    detect_skew: &mut impl FnMut(&OcrRaster, f64) -> DeskewResult,
    read: &mut impl FnMut(&OcrRaster, f64) -> Result<PassesReading, String>,
) -> Result<ResolvedGeometry, String> {
    if is_cancelled() {
        return Err("the job was cancelled".into());
    }
    let mut current_dpi = initial_dpi;
    let mut detected_turn = initial_turn;
    let mut detected_skew_degrees: Option<f64> = None;
    let mut current_reading = {
        let base = rotated_raster.as_ref().unwrap_or(&rendered_raster);
        read(base, current_dpi)?
    };

    let first_deskew = raster::horizontal_deskew_readability(&current_reading.pages);
    let baseline_tilt = raster::tilted_baseline_degrees(&current_reading.pages);
    let mut retried = false;

    // Only measure page tilt when the straight-page fast path cannot explain
    // Reading 1 (e.g. collapsed layout or consistently slanted baselines), so
    // straight, falsely-turned, and flat upside-down pages pay zero skew work.
    if allow_skew_retry
        && raster::should_check_skew(
            &current_reading.pages,
            &first_deskew,
            baseline_tilt,
            rotated_raster.is_some(),
            allow_orientation_retry,
            allow_upside_down_retry,
        )
    {
        if is_cancelled() {
            return Err("the job was cancelled".into());
        }
        let base_raster = rotated_raster.as_ref().unwrap_or(&rendered_raster);
        let skew = detect_skew(base_raster, current_dpi);
        if skew.accepted && skew.angle_degrees.abs() >= raster::MIN_TILT_DEGREES {
            let baseline_agreed = baseline_tilt.is_some_and(|b| {
                b.signum() == skew.angle_degrees.signum() && (b - skew.angle_degrees).abs() <= 2.5
            });
            if !first_deskew.clearly_readable() || baseline_agreed {
                if is_cancelled() {
                    return Err("the job was cancelled".into());
                }
                if let Some((straight, scale)) = base_raster.deskewed(skew.angle_degrees) {
                    let straight_dpi = (current_dpi * scale).max(1.0);
                    retried = true;
                    match read(&straight, straight_dpi) {
                        Ok(other) => {
                            let score = raster::horizontal_deskew_readability(&other.pages);
                            if raster::prefers_deskewed_reading(
                                &first_deskew,
                                &score,
                                baseline_agreed,
                            ) {
                                detected_skew_degrees = Some(skew.angle_degrees);
                                rotated_raster = Some(straight);
                                current_dpi = straight_dpi;
                                current_reading = other;
                            }
                        }
                        Err(error) if is_cancelled() => return Err(error),
                        Err(_) => {}
                    }
                }
            }
        }
    }

    if !retried && allow_orientation_retry {
        if rotated_raster.is_some() {
            if !first_deskew.clearly_readable() {
                if is_cancelled() {
                    return Err("the job was cancelled".into());
                }
                match read(&rendered_raster, initial_dpi) {
                    Ok(upright) => {
                        let upright_score = raster::horizontal_deskew_readability(&upright.pages);
                        if !first_deskew.beats_upright(&upright_score) {
                            detected_turn = None;
                            rotated_raster = None;
                            current_dpi = initial_dpi;
                            current_reading = upright;
                        }
                    }
                    Err(error) if is_cancelled() => return Err(error),
                    Err(_) => {}
                }
            }
        } else if allow_upside_down_retry && first_deskew.letters.may_be_upside_down() {
            // Sparse print can fall outside both orientation crops. Only
            // retry a single script, as the first may be a minority here,
            // and score only horizontal lines so sideways blocks go to
            // `sideways::doubtful` without turning the whole page.
            if is_cancelled() {
                return Err("the job was cancelled".into());
            }
            if let Some(turned) = rendered_raster.turned(180) {
                match read(&turned, initial_dpi) {
                    Ok(other) => {
                        let score = raster::horizontal_readability(&other.pages);
                        if score.clearly_readable() && score.beats(&first_deskew.letters) {
                            detected_turn = Some(180);
                            rotated_raster = Some(turned);
                            current_dpi = initial_dpi;
                            current_reading = other;
                        }
                    }
                    Err(error) if is_cancelled() => return Err(error),
                    Err(_) => {}
                }
            }
        }
    }

    Ok(ResolvedGeometry {
        active_raster: rotated_raster.unwrap_or(rendered_raster),
        active_dpi: current_dpi,
        reading: current_reading,
        detected_turn,
        detected_skew_degrees,
    })
}

pub(crate) enum PageCpuOutcome {
    Done(Box<OcrCheckpoint>),
    NeedsUpsample {
        lifted_dpi: f64,
        inherited: InheritedGeometry,
    },
    NeedsEarlyPrint(Box<EarlyPrintResume>),
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn recognize_page_cpu(
    request: &selection::Request,
    prepared: PreparedOcrPageRaster,
    dpi: f64,
    attempt: u8,
    inherited: InheritedGeometry,
    initial_diagnostics: Vec<OcrDiagnostic>,
    config: &PageRecognizeConfig,
    models: &ModelStore,
    page_threads: usize,
) -> Result<PageCpuOutcome, String> {
    if models.is_cancelled() {
        return Err("the job was cancelled".into());
    }
    let page_number = request.page_number;
    let plan = recognition::plan(&request.languages)?;
    let (raw_w, raw_h, raw_rgb) = prepared.into_rgb().map_err(|e| e.to_string())?;
    let raw = OcrRaster::from_rgb(raw_w, raw_h, raw_rgb);

    let mut rendered_raster = match config.preprocessing_mode {
        Some(mode) => preprocess_raster(raw, page_number, dpi, mode),
        None => raw,
    };
    rendered_raster.compact_grayscale();
    let prior_clean_skew = affine_skew_degrees(rendered_raster.preprocess_inverse);

    let mut page_diagnostics = initial_diagnostics;
    let mut initial_turn: Option<u16> = None;
    let mut initial_rotated: Option<OcrRaster> = None;
    let mut initial_dpi = dpi;
    let mut already_deskewed = prior_clean_skew.abs() >= 0.25;

    if attempt == 0 {
        let prediction = rendered_raster.detect_orientation();
        if let Some(turn) = raster::detected_turn(&prediction) {
            if let Some(rotated) = rendered_raster.turned(turn) {
                initial_turn = Some(turn);
                initial_rotated = Some(rotated);
            }
        }
    } else {
        if let Some(turn) = inherited.turn {
            if models.is_cancelled() {
                return Err("the job was cancelled".into());
            }
            if let Some(rotated) = rendered_raster.turned(turn) {
                initial_turn = Some(turn);
                initial_rotated = Some(rotated);
            }
        }
        if let Some(remaining_skew) =
            remaining_inherited_skew(inherited.skew_degrees, prior_clean_skew)
        {
            if models.is_cancelled() {
                return Err("the job was cancelled".into());
            }
            let base = initial_rotated.as_ref().unwrap_or(&rendered_raster);
            if let Some((straight, scale)) = base.deskewed(remaining_skew) {
                initial_dpi = (dpi * scale).max(1.0);
                initial_rotated = Some(straight);
                already_deskewed = true;
            }
        } else if inherited.skew_degrees.is_some() {
            already_deskewed = true;
        }
    }

    let is_cancelled = || models.is_cancelled();
    let mut detect_skew = |raster: &OcrRaster, raster_dpi: f64| raster.detect_skew(raster_dpi);
    let mut read = |raster: &OcrRaster, raster_dpi: f64| {
        read_all_passes(raster, &plan, raster_dpi, config, models, page_threads)
    };
    let resolved = resolve_page_geometry(
        rendered_raster,
        initial_turn,
        initial_rotated,
        initial_dpi,
        attempt == 0,
        attempt == 0 && plan.passes.len() == 1,
        attempt == 0 || !already_deskewed,
        &is_cancelled,
        &mut detect_skew,
        &mut read,
    )?;

    if attempt == 0 {
        if let Some(lifted_dpi) = raster::upsample_dpi(
            dpi,
            &resolved.active_raster.policy_raster(),
            &resolved.reading.pages,
        ) {
            return Ok(PageCpuOutcome::NeedsUpsample {
                lifted_dpi,
                inherited: InheritedGeometry {
                    turn: resolved.detected_turn,
                    skew_degrees: resolved
                        .detected_skew_degrees
                        .map(|skew| prior_clean_skew + skew),
                },
            });
        }
    }

    let active_raster = resolved.active_raster;
    let active_dpi = resolved.active_dpi;
    let mut pages = resolved.reading.pages;
    let mut edits = Edits::new();

    if plan.passes.len() == 1 {
        let pass = &plan.passes[0];
        if recognition::can_read_early_print(&request.languages)
            && early::signature(pages.iter().flat_map(Page::words).map(|w| w.text.as_str()))
        {
            if !models.early_print_ready(&pass.languages) {
                return Ok(PageCpuOutcome::NeedsEarlyPrint(Box::new(
                    EarlyPrintResume {
                        active_raster,
                        pages,
                        dpi: active_dpi,
                        page_diagnostics,
                        languages: pass.languages.clone(),
                        ordered_models: pass.models.clone(),
                    },
                )));
            }
            match read_early_print(
                &active_raster,
                active_dpi,
                &pass.languages,
                &pass.models,
                &pages,
                config,
                models,
                page_threads,
            ) {
                Ok(Some((early_pages, early_edits))) => {
                    pages = early_pages;
                    edits = early_edits;
                }
                Ok(None) => {}
                Err(error) => {
                    page_diagnostics.push(OcrDiagnostic {
                        code: OcrDiagnosticCode::EarlyPrintUnavailable,
                        severity: OcrDiagnosticSeverity::Warning,
                        page_number: Some(page_number),
                        message: format!(
                            "The page looks like early print, but the early-print models could not run: {error}"
                        ),
                    });
                }
            }
        }
    } else if let Some(syriac_page) = resolved.reading.syriac_page {
        if syriac::needs_reread(&syriac_page) {
            if models.is_cancelled() {
                return Err("the job was cancelled".into());
            }
            if let Some(syriac_pass) = plan.passes.iter().find(|p| p.script == Script::Syriac) {
                if let Ok(recognizer) = models.recognizer_for(
                    &syriac_pass.languages,
                    &syriac_pass.models,
                    active_dpi,
                    &config.policy_options,
                    config.quality,
                    false,
                ) {
                    if let Some((alternate, region)) =
                        run_syriac_reread(&syriac_page, &active_raster, &recognizer, page_threads)
                    {
                        if let Some(first_page) = pages.first_mut() {
                            syriac::apply(first_page, &alternate, region);
                        }
                    } else if models.is_cancelled() {
                        return Err("the job was cancelled".into());
                    }
                }
            }
        }
    }

    finalize_page_checkpoint(
        request,
        &active_raster,
        &plan,
        active_dpi,
        pages,
        edits,
        page_diagnostics,
        config,
        models,
        page_threads,
    )
}

pub(crate) fn resume_early_print_page(
    request: &selection::Request,
    resume: EarlyPrintResume,
    config: &PageRecognizeConfig,
    models: &ModelStore,
    page_threads: usize,
) -> Result<PageCpuOutcome, String> {
    let plan = recognition::plan(&request.languages)?;
    let mut pages = resume.pages;
    let mut edits = Edits::new();
    let mut page_diagnostics = resume.page_diagnostics;
    match read_early_print(
        &resume.active_raster,
        resume.dpi,
        &resume.languages,
        &resume.ordered_models,
        &pages,
        config,
        models,
        page_threads,
    ) {
        Ok(Some((early_pages, early_edits))) => {
            pages = early_pages;
            edits = early_edits;
        }
        Ok(None) => {}
        Err(error) => {
            page_diagnostics.push(OcrDiagnostic {
                code: OcrDiagnosticCode::EarlyPrintUnavailable,
                severity: OcrDiagnosticSeverity::Warning,
                page_number: Some(request.page_number),
                message: format!(
                    "The page looks like early print, but the early-print models could not run: {error}"
                ),
            });
        }
    }
    finalize_page_checkpoint(
        request,
        &resume.active_raster,
        &plan,
        resume.dpi,
        pages,
        edits,
        page_diagnostics,
        config,
        models,
        page_threads,
    )
}

#[allow(clippy::too_many_arguments)]
fn finalize_page_checkpoint(
    request: &selection::Request,
    active_raster: &OcrRaster,
    plan: &recognition::Plan,
    dpi: f64,
    mut pages: Vec<Page>,
    mut edits: Edits,
    mut page_diagnostics: Vec<OcrDiagnostic>,
    config: &PageRecognizeConfig,
    models: &ModelStore,
    page_threads: usize,
) -> Result<PageCpuOutcome, String> {
    let page_number = request.page_number;

    // Early-print edits count words in recognition order, which a second
    // reading would change.
    if edits.is_empty() {
        for block in sideways::doubtful(&pages) {
            let Some(cropped) = active_raster.crop(block.crop()) else {
                continue;
            };
            let Some(turned) = cropped.raster.turned(block.detected_turn()) else {
                continue;
            };
            let Some(inverse) = turned.preprocess_inverse else {
                continue;
            };
            // If this optional reading fails, the first one stays.
            if let Ok(reread) = recognize_raster(&turned, plan, dpi, config, models, page_threads) {
                block.resolve(&mut pages, reread, inverse, (cropped.left, cropped.top));
            } else if models.is_cancelled() {
                return Err("the job was cancelled".into());
            }
        }
    }

    if let Some(diagnostic) = &active_raster.diagnostic {
        page_diagnostics.push(diagnostic.clone());
    }

    let lone = pages.iter().flat_map(Page::words).next().is_none();
    if lone {
        // An optional reading: if it fails, the page is as empty as it was.
        if let Ok(Some(found)) =
            read_lone_characters(active_raster, plan, dpi, config, models, page_threads)
        {
            pages = found;
        } else if models.is_cancelled() {
            return Err("the job was cancelled".into());
        }
    }

    // Keep the single-block reading in row order. On isolated characters the
    // layout model can invent figures or spanning cells across those rows.
    let layout_analysis = (!lone).then(|| active_raster.analyze_layout());

    let layout = layout_analysis.as_ref().and_then(|analysis| {
        Layout::new(
            analysis,
            active_raster.width as f64,
            active_raster.height as f64,
        )
    });

    if let Some(layout) = &layout {
        if edits.is_empty() {
            if let Some(gutter) = layout.bridged(&pages) {
                let [left_box, right_box] = layout.column_crops(gutter);
                if let (Ok(Some(left_pages)), Ok(Some(right_pages))) = (
                    recognize_column_crop(
                        active_raster,
                        left_box,
                        plan,
                        dpi,
                        config,
                        models,
                        page_threads,
                    ),
                    recognize_column_crop(
                        active_raster,
                        right_box,
                        plan,
                        dpi,
                        config,
                        models,
                        page_threads,
                    ),
                ) {
                    layout::replace_columns(
                        &mut pages,
                        left_pages,
                        right_pages,
                        gutter,
                        active_raster.width as f64,
                        active_raster.height as f64,
                    );
                } else if models.is_cancelled() {
                    // A page without its columns must not be saved as done.
                    return Err("the job was cancelled".into());
                }
            }
        }
        layout.filter_figures(&mut pages, &mut edits);
    }

    let checkpoint_words = extract_checkpoint_words(&pages, &edits);
    let mut built_layer = layer::build(
        &pages,
        &active_raster.policy_raster(),
        &edits,
        &request.painted_text_boxes,
    );
    if request.partly_readable {
        built_layer.filter_partly_read(&request.painted_text_boxes);
    }

    if let Some(layout) = &layout {
        layout.apply(&mut built_layer);
        let candidates = layout.table_candidates();
        if !candidates.is_empty() {
            let mut assignments = Vec::new();
            for (idx, table_bbox) in candidates.into_iter().enumerate() {
                let table_words = tables::model_words(&built_layer, table_bbox);
                if table_words.len() < 2 {
                    continue;
                }
                if let Some(grid) = active_raster.analyze_table_grid(table_bbox, &table_words) {
                    assignments.push(Assignment {
                        table_id: (idx + 1) as u32,
                        table_bbox,
                        grid,
                    });
                }
            }
            if !assignments.is_empty() {
                tables::apply(&mut built_layer, &assignments);
            }
        }
    }

    let Some(final_layer) = built_layer.into_replacement() else {
        page_diagnostics.push(OcrDiagnostic {
            code: OcrDiagnosticCode::NoTextRecognized,
            severity: OcrDiagnosticSeverity::Warning,
            page_number: Some(page_number),
            message: "No text was recognized on the page; it keeps its existing text layer".into(),
        });
        return Ok(PageCpuOutcome::Done(Box::new(OcrCheckpoint {
            version: CHECKPOINT_VERSION,
            recognizer: evb_ocr::REVISION,
            page_number,
            layer: None,
            text: String::new(),
            words: Vec::new(),
            mean_confidence: None,
            diagnostics: page_diagnostics,
        })));
    };

    let serialized = serde_json::to_vec(&final_layer).map_err(|e| e.to_string())?;
    validate_layer_json(&serialized).map_err(|e| e.to_string())?;
    let text = final_layer.text();
    let mean_confidence = if checkpoint_words.is_empty() {
        None
    } else {
        let sum: f64 = checkpoint_words.iter().map(|w| w.confidence).sum();
        Some(sum / checkpoint_words.len() as f64)
    };

    Ok(PageCpuOutcome::Done(Box::new(OcrCheckpoint {
        version: CHECKPOINT_VERSION,
        recognizer: evb_ocr::REVISION,
        page_number,
        layer: Some(final_layer),
        text,
        words: checkpoint_words,
        mean_confidence,
        diagnostics: page_diagnostics,
    })))
}

fn run_syriac_reread(
    syriac_page: &Page,
    raster: &OcrRaster,
    recognizer: &Recognizer,
    page_threads: usize,
) -> Option<(Page, Option<syriac::Region>)> {
    if let Some(crop_rect) = syriac::crop(syriac_page) {
        if let Some(cropped) = raster.crop(crop_rect) {
            let reduced = cropped.raster.reduce_four_fifths();
            if let Ok(rec) =
                recognizer.recognize_page_borrowed_with_threads(reduced.as_ref(), page_threads)
            {
                return Some((
                    rec.page,
                    Some(syriac::Region {
                        left: cropped.left,
                        top: cropped.top,
                        width: cropped.raster.width as f64,
                        height: cropped.raster.height as f64,
                    }),
                ));
            }
        }
    }
    let reduced = raster.reduce_four_fifths();
    recognizer
        .recognize_page_borrowed_with_threads(reduced.as_ref(), page_threads)
        .ok()
        .map(|rec| (rec.page, None))
}

#[allow(clippy::too_many_arguments)]
fn read_early_print(
    raster: &OcrRaster,
    dpi: f64,
    languages: &[String],
    ordered_models: &[String],
    initial_pages: &[Page],
    config: &PageRecognizeConfig,
    models: &ModelStore,
    page_threads: usize,
) -> Result<Option<(Vec<Page>, Edits)>, String> {
    let long_s_langs = [String::from("ita_old")];
    let long_s_rec = models.recognizer_for(
        &long_s_langs,
        &long_s_langs,
        dpi,
        &config.policy_options,
        config.quality,
        true,
    )?;
    let long_s =
        long_s_rec.recognize_page_borrowed_with_threads(raster.as_ocr_image(), page_threads)?;
    if !early::confirms(initial_pages, &long_s.glyphs) {
        return Ok(None);
    }

    let reuse_base_as_ligatures = languages.len() == 1 && languages[0] == "fra";
    let dictionary = models.early_print_dictionary(languages)?;

    let base_rec = models.recognizer_for(
        languages,
        ordered_models,
        dpi,
        &config.policy_options,
        config.quality,
        true,
    )?;
    let base =
        base_rec.recognize_page_borrowed_with_threads(raster.as_ocr_image(), page_threads)?;

    // Verify character pass words match page hierarchy word-for-word.
    let glyph_words: Vec<String> = base
        .glyphs
        .iter()
        .flat_map(|line| &line.words)
        .map(|word| {
            let joined: String = word.chars.iter().map(|g| g.text.as_str()).collect();
            joined
                .trim()
                .trim_end_matches(['\u{200e}', '\u{200f}'])
                .nfc()
                .collect()
        })
        .collect();
    let page_words: Vec<String> = base
        .page
        .words()
        .map(|word| word.text.nfc().collect())
        .collect();
    if glyph_words != page_words {
        return Err(
            "OCR recognizer listed different words in its page hierarchy and characters".into(),
        );
    }

    let ligatures = if reuse_base_as_ligatures {
        early::project(initial_pages)
    } else {
        let fra_langs = [String::from("fra")];
        let fra_rec = models.recognizer_for(
            &fra_langs,
            &fra_langs,
            dpi,
            &config.policy_options,
            config.quality,
            false,
        )?;
        let fra =
            fra_rec.recognize_page_borrowed_with_threads(raster.as_ocr_image(), page_threads)?;
        early::project(&[fra.page])
    };

    let planned_edits = early::edits(
        &early::Readings {
            base: base.glyphs,
            long_s: long_s.glyphs,
            ligatures,
        },
        &dictionary,
        languages.iter().any(|l| l == "lat"),
    );
    let edits: Edits = planned_edits
        .into_iter()
        .map(|edit| (edit.word, edit.to))
        .collect();
    Ok(Some((vec![base.page], edits)))
}

/// Second reading of a page on which no pass found a word. Automatic page layout
/// needs neighbouring characters to see a line of text, so a table of single
/// digits looks empty to it. Reading the page as one block finds them, but also
/// finds "text" in specks and pictures, so the reading counts only as a whole.
fn read_lone_characters(
    raster: &OcrRaster,
    plan: &recognition::Plan,
    dpi: f64,
    config: &PageRecognizeConfig,
    models: &ModelStore,
    page_threads: usize,
) -> Result<Option<Vec<Page>>, String> {
    const SINGLE_BLOCK: u8 = 6;
    if config.policy_options.page_segmentation_mode.is_some() {
        return Ok(None);
    }
    let options = PolicyOptions {
        page_segmentation_mode: Some(SINGLE_BLOCK),
        ..config.policy_options.clone()
    };
    // In one block the rules of a table join its cells.
    let Some(raster) = raster.without_rules(dpi) else {
        return Ok(None);
    };
    for pass in &plan.passes {
        let recognizer = models.recognizer_for(
            &pass.languages,
            &pass.models,
            dpi,
            &options,
            config.quality,
            false,
        )?;
        let page = recognizer
            .recognize_page_borrowed_with_threads(raster.as_ocr_image(), page_threads)?
            .page;
        if certain(&page) {
            return Ok(Some(vec![page]));
        }
    }
    Ok(None)
}

/// Whether nearly every word of a doubtful reading is a sure one.
fn certain(page: &Page) -> bool {
    let (mut words, mut sure) = (0, 0);
    for word in page.words() {
        words += 1;
        sure += usize::from(word.confidence >= 75. && word.text.chars().any(char::is_alphanumeric));
    }
    words >= 3 && sure * 10 >= words * 9
}

#[test]
fn a_failed_optional_read_can_finish_an_empty_page_unless_cancelled() {
    let request = selection::Request {
        page_number: 1,
        languages: vec!["ara".into()],
        painted_text_boxes: Vec::new(),
        partly_readable: false,
    };
    let plan = recognition::plan(&request.languages).unwrap();
    let config = PageRecognizeConfig {
        quality: OcrQualityProfile::Balanced,
        preprocessing_mode: None,
        policy_options: PolicyOptions {
            quality_profile: None,
            page_segmentation_mode: None,
        },
    };
    // A mark triggers the second reading. No model is available for it.
    let mut rgb = vec![255; 16 * 16 * 3];
    rgb[0..3].fill(0);
    let raster = OcrRaster::from_rgb(16, 16, rgb);
    let finish = |cancelled| {
        let models = ModelStore::new(HashMap::new(), Some(Arc::new(AtomicBool::new(cancelled))));
        finalize_page_checkpoint(
            &request,
            &raster,
            &plan,
            240.,
            Vec::new(),
            Edits::new(),
            Vec::new(),
            &config,
            &models,
            1,
        )
    };
    assert!(matches!(finish(false), Ok(PageCpuOutcome::Done(page)) if page.layer.is_none()));
    assert_eq!(finish(true).err().as_deref(), Some("the job was cancelled"));
}

#[test]
fn only_a_sure_reading_of_lone_characters_counts() {
    let page = |words: &[(&str, f64)]| -> Page {
        let words = words
            .iter()
            .map(|&(text, confidence)| evb_ocr_policy::Word {
                text: text.into(),
                confidence,
                ..Default::default()
            })
            .collect();
        Page {
            blocks: vec![evb_ocr_policy::Block {
                paragraphs: vec![evb_ocr_policy::Paragraph {
                    lines: vec![evb_ocr_policy::Line {
                        words,
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    };
    assert!(certain(&page(&[("5", 96.), ("2", 79.), ("6", 93.)])));
    assert!(!certain(&page(&[])));
    assert!(!certain(&page(&[("1", 96.)])));
    assert!(!certain(&page(&[("-", 96.), (".", 95.), ("|", 91.)])));
    assert!(!certain(&page(&[
        ("8", 86.),
        ("o", 45.),
        ("e", 30.),
        ("2", 90.)
    ])));
}

fn recognize_column_crop(
    raster: &OcrRaster,
    crop_box: [f64; 4],
    plan: &recognition::Plan,
    dpi: f64,
    config: &PageRecognizeConfig,
    models: &ModelStore,
    page_threads: usize,
) -> Result<Option<Vec<Page>>, String> {
    let Some(cropped) = raster.crop(crop_box) else {
        return Ok(None);
    };
    let mut pages = recognize_raster(&cropped.raster, plan, dpi, config, models, page_threads)?;
    layout::offset(&mut pages, cropped.left, cropped.top);
    Ok(Some(pages))
}

/// Reads part of a page with every pass of its plan.
fn recognize_raster(
    raster: &OcrRaster,
    plan: &recognition::Plan,
    dpi: f64,
    config: &PageRecognizeConfig,
    models: &ModelStore,
    page_threads: usize,
) -> Result<Vec<Page>, String> {
    let mut crop_pass_pages: Vec<Vec<Page>> = Vec::with_capacity(plan.passes.len());
    for pass in &plan.passes {
        let rec = models.recognizer_for(
            &pass.languages,
            &pass.models,
            dpi,
            &config.policy_options,
            config.quality,
            false,
        )?;
        let result =
            rec.recognize_page_borrowed_with_threads(raster.as_ocr_image(), page_threads)?;
        crop_pass_pages.push(vec![result.page]);
    }
    if crop_pass_pages.len() == 1 {
        Ok(crop_pass_pages.remove(0))
    } else {
        let readings: Vec<Reading> = plan
            .passes
            .iter()
            .zip(crop_pass_pages)
            .map(|(pass, pages)| Reading {
                script: pass.script,
                languages: pass.languages.clone(),
                pages,
                lexicon: models.pass_lexicon(&pass.models),
            })
            .collect();
        Ok(fusion::fuse(&readings))
    }
}

fn extract_checkpoint_words(pages: &[Page], edits: &Edits) -> Vec<OcrCheckpointWord> {
    let mut out = Vec::new();
    for (ordinal, word) in pages.iter().flat_map(Page::words).enumerate() {
        let raw = edits.get(&ordinal).unwrap_or(&word.text);
        let mut text = layer::normalize_micro(raw, word.lang.as_deref());
        text.retain(|c| !c.is_control());
        let trimmed = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if !trimmed.is_empty() {
            out.push(OcrCheckpointWord {
                text: trimmed.to_owned(),
                bbox: word.bbox,
                confidence: word.confidence,
            });
        }
    }
    out
}

#[cfg(test)]
mod geometry_tests {
    use super::*;

    fn test_raster() -> OcrRaster {
        OcrRaster::from_rgb(64, 48, vec![255u8; 64 * 48 * 3])
    }

    fn reading_with_text(text: &str, conf: f64) -> PassesReading {
        let words = text
            .split_whitespace()
            .map(|w| evb_ocr_policy::Word {
                text: w.into(),
                confidence: conf,
                ..Default::default()
            })
            .collect();
        PassesReading {
            pages: vec![Page {
                blocks: vec![evb_ocr_policy::Block {
                    paragraphs: vec![evb_ocr_policy::Paragraph {
                        lines: vec![evb_ocr_policy::Line {
                            words,
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            syriac_page: None,
        }
    }

    #[test]
    fn resolve_page_geometry_never_exceeds_two_readings_even_on_failed_skew_and_upside_down() {
        let mut calls = 0usize;
        let cancelled = AtomicBool::new(false);
        let resolved = resolve_page_geometry(
            test_raster(),
            None,
            None,
            300.0,
            true,
            true,
            true,
            &|| cancelled.load(Ordering::Relaxed),
            &mut |_, _| DeskewResult {
                angle_degrees: 6.0,
                confidence: 5.0,
                accepted: true,
            },
            &mut |_, _| {
                calls += 1;
                // Looks upside down (low-conf letters) on both Reading 1 and Reading 2.
                Ok(reading_with_text("gnidaer latnoziroh deppilf", 20.0))
            },
        )
        .unwrap();
        assert_eq!(calls, 2, "must never run a third reading of the same page");
        assert_eq!(resolved.detected_turn, None);
        assert_eq!(resolved.detected_skew_degrees, None);
    }

    #[test]
    fn resolve_page_geometry_preserves_turn_on_turned_and_tilted_page_in_two_reads() {
        let raw = test_raster();
        let turned = raw.turned(90).unwrap();
        let mut calls = 0usize;
        let resolved = resolve_page_geometry(
            raw,
            Some(90),
            Some(turned),
            300.0,
            true,
            true,
            true,
            &|| false,
            &mut |_, _| DeskewResult {
                angle_degrees: 10.0,
                confidence: 6.0,
                accepted: true,
            },
            &mut |_, _| {
                calls += 1;
                if calls == 1 {
                    Ok(reading_with_text("", 0.0))
                } else {
                    Ok(reading_with_text(
                        "the quiet archive records measurements",
                        95.0,
                    ))
                }
            },
        )
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(resolved.detected_turn, Some(90));
        assert_eq!(resolved.detected_skew_degrees, Some(10.0));
        let inv = resolved
            .active_raster
            .preprocess_inverse
            .expect("composed turn+tilt inverse");
        let total = inv[1].atan2(inv[0]).to_degrees();
        assert!((total - 100.0).abs() < 1e-6, "got {total}");
    }

    #[test]
    fn resolve_page_geometry_keeps_first_reading_on_second_error_unless_cancelled() {
        let cancelled = AtomicBool::new(false);
        let mut calls = 0usize;
        let kept = resolve_page_geometry(
            test_raster(),
            None,
            None,
            300.0,
            true,
            true,
            true,
            &|| cancelled.load(Ordering::Relaxed),
            &mut |_, _| DeskewResult {
                angle_degrees: 7.0,
                confidence: 5.0,
                accepted: true,
            },
            &mut |_, _| {
                calls += 1;
                if calls == 1 {
                    Ok(reading_with_text("partial text", 40.0))
                } else {
                    Err("transient inference error".into())
                }
            },
        )
        .expect("non-cancel error in Reading 2 must keep Reading 1");
        assert_eq!(calls, 2);
        assert_eq!(kept.detected_skew_degrees, None);
        assert_eq!(kept.reading.pages[0].words().count(), 2);

        // Now cancel during Reading 2 and verify cancellation propagates.
        let cancelled = AtomicBool::new(false);
        let mut calls = 0usize;
        let err = resolve_page_geometry(
            test_raster(),
            None,
            None,
            300.0,
            true,
            true,
            true,
            &|| cancelled.load(Ordering::Relaxed),
            &mut |_, _| DeskewResult {
                angle_degrees: 7.0,
                confidence: 5.0,
                accepted: true,
            },
            &mut |_, _| {
                calls += 1;
                if calls == 1 {
                    Ok(reading_with_text("partial text", 40.0))
                } else {
                    cancelled.store(true, Ordering::Relaxed);
                    Err("the job was cancelled".into())
                }
            },
        )
        .err()
        .expect("cancellation during Reading 2 must fail");
        assert_eq!(err, "the job was cancelled");
    }

    #[test]
    fn resolve_page_geometry_falls_back_to_180_when_straight_upside_down() {
        let mut calls = 0usize;
        let resolved = resolve_page_geometry(
            test_raster(),
            None,
            None,
            300.0,
            true,
            true,
            true,
            &|| false,
            &mut |_, _| DeskewResult::default(),
            &mut |_, _| {
                calls += 1;
                if calls == 1 {
                    Ok(reading_with_text("gnidaer latnoziroh deppilf", 20.0))
                } else {
                    Ok(reading_with_text("horizontal reading recovered", 95.0))
                }
            },
        )
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(resolved.detected_turn, Some(180));
        assert_eq!(resolved.detected_skew_degrees, None);
    }

    #[test]
    fn remaining_inherited_skew_avoids_double_rotation_after_clean_deskew() {
        assert_eq!(remaining_inherited_skew(Some(7.0), 6.9), None);
        assert_eq!(remaining_inherited_skew(Some(7.0), 0.0), Some(7.0));
        let rem = remaining_inherited_skew(Some(9.0), 5.0).unwrap();
        assert!((rem - 4.0).abs() < 1e-9);
    }

    fn reading_with_flat_lines(lines: &[&str], conf: f64) -> PassesReading {
        PassesReading {
            pages: vec![Page {
                blocks: vec![evb_ocr_policy::Block {
                    paragraphs: vec![evb_ocr_policy::Paragraph {
                        lines: lines
                            .iter()
                            .map(|line| evb_ocr_policy::Line {
                                baseline: Some(evb_ocr_policy::Baseline {
                                    slope: 0.0,
                                    intercept: 0.0,
                                }),
                                words: line
                                    .split_whitespace()
                                    .map(|w| evb_ocr_policy::Word {
                                        text: w.into(),
                                        confidence: conf,
                                        ..Default::default()
                                    })
                                    .collect(),
                                ..Default::default()
                            })
                            .collect(),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            syriac_page: None,
        }
    }

    #[test]
    fn resolve_page_geometry_skips_skew_on_falsely_turned_straight_page() {
        let raw = test_raster();
        let turned = raw.turned(180).unwrap();
        let mut skew_calls = 0usize;
        let mut read_calls = 0usize;
        let resolved = resolve_page_geometry(
            raw,
            Some(180),
            Some(turned),
            200.0,
            true,
            true,
            true,
            &|| false,
            &mut |_, _| {
                skew_calls += 1;
                DeskewResult {
                    angle_degrees: 5.0,
                    confidence: 4.0,
                    accepted: true,
                }
            },
            &mut |_, _| {
                read_calls += 1;
                if read_calls == 1 {
                    Ok(reading_with_flat_lines(
                        &["gnidaer latnoziroh deppilf", "erom sdrow erom txet"],
                        16.7,
                    ))
                } else {
                    Ok(reading_with_flat_lines(
                        &["clear upright greek archive", "every line reads cleanly"],
                        95.0,
                    ))
                }
            },
        )
        .unwrap();
        assert_eq!(
            skew_calls, 0,
            "falsely turned straight page must skip detect_skew and go straight to upright fallback"
        );
        assert_eq!(read_calls, 2);
        assert_eq!(resolved.detected_turn, None);
        assert_eq!(resolved.detected_skew_degrees, None);
    }

    #[test]
    fn resolve_page_geometry_skips_skew_on_falsely_turned_sideways_straight_page() {
        let raw = test_raster();
        let turned = raw.turned(90).unwrap();
        let mut skew_calls = 0usize;
        let mut read_calls = 0usize;
        let resolved = resolve_page_geometry(
            raw,
            Some(90),
            Some(turned),
            200.0,
            true,
            true,
            true,
            &|| false,
            &mut |_, _| {
                skew_calls += 1;
                DeskewResult::default()
            },
            &mut |_, _| {
                read_calls += 1;
                if read_calls == 1 {
                    Ok(PassesReading {
                        pages: vec![Page {
                            blocks: vec![evb_ocr_policy::Block {
                                paragraphs: vec![evb_ocr_policy::Paragraph {
                                    lines: vec![evb_ocr_policy::Line {
                                        text_angle: Some(90.0),
                                        words: "clear upright archive lines"
                                            .split_whitespace()
                                            .map(|w| evb_ocr_policy::Word {
                                                text: w.into(),
                                                confidence: 95.0,
                                                ..Default::default()
                                            })
                                            .collect(),
                                        ..Default::default()
                                    }],
                                    ..Default::default()
                                }],
                                ..Default::default()
                            }],
                            ..Default::default()
                        }],
                        syriac_page: None,
                    })
                } else {
                    Ok(reading_with_flat_lines(
                        &["clear upright archive lines", "every word stays straight"],
                        95.0,
                    ))
                }
            },
        )
        .unwrap();
        assert_eq!(skew_calls, 0);
        assert_eq!(read_calls, 2);
        assert_eq!(resolved.detected_turn, None);
        assert_eq!(resolved.detected_skew_degrees, None);
    }

    #[test]
    fn resolve_page_geometry_skips_skew_on_flat_upside_down_and_degraded_straight_pages() {
        // Flat 180-deg upside-down page skips skew and flips 180 directly.
        let mut skew_calls = 0usize;
        let mut read_calls = 0usize;
        let flipped = resolve_page_geometry(
            test_raster(),
            None,
            None,
            200.0,
            true,
            true,
            true,
            &|| false,
            &mut |_, _| {
                skew_calls += 1;
                DeskewResult::default()
            },
            &mut |_, _| {
                read_calls += 1;
                if read_calls == 1 {
                    Ok(reading_with_flat_lines(
                        &["gnidaer latnoziroh deppilf", "sdrow erom ni enil"],
                        22.0,
                    ))
                } else {
                    Ok(reading_with_flat_lines(
                        &["horizontal reading recovered", "more words in line"],
                        95.0,
                    ))
                }
            },
        )
        .unwrap();
        assert_eq!(skew_calls, 0);
        assert_eq!(read_calls, 2);
        assert_eq!(flipped.detected_turn, Some(180));

        // Degraded straight page with flat baselines skips skew completely (1 read).
        let mut deg_skew_calls = 0usize;
        let mut deg_read_calls = 0usize;
        let degraded = resolve_page_geometry(
            test_raster(),
            None,
            None,
            200.0,
            true,
            true,
            true,
            &|| false,
            &mut |_, _| {
                deg_skew_calls += 1;
                DeskewResult::default()
            },
            &mut |_, _| {
                deg_read_calls += 1;
                Ok(reading_with_flat_lines(
                    &[
                        "the quiet archive records each measurement",
                        "a reader follows the numbered route cleanly",
                    ],
                    74.0,
                ))
            },
        )
        .unwrap();
        assert_eq!(deg_skew_calls, 0);
        assert_eq!(deg_read_calls, 1);
        assert_eq!(degraded.detected_skew_degrees, None);
    }
}
