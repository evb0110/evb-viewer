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
    pub(crate) raster_bytes: u64,
    pub(crate) quality: OcrQualityProfile,
    pub(crate) preprocessing_mode: Option<OcrPreprocessingMode>,
    pub(crate) policy_options: PolicyOptions,
}

pub(crate) struct EarlyPrintResume {
    blank: bool,
    pub(crate) active_raster: OcrRaster,
    pub(crate) pages: Vec<Page>,
    pub(crate) dpi: f64,
    pub(crate) page_diagnostics: Vec<OcrDiagnostic>,
    pub(crate) languages: Vec<String>,
    pub(crate) ordered_models: Vec<String>,
}

pub(crate) enum PageCpuOutcome {
    Done(Box<OcrCheckpoint>),
    NeedsUpsample {
        lifted_dpi: f64,
        detected_turn: Option<u16>,
    },
    NeedsEarlyPrint(Box<EarlyPrintResume>),
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn recognize_page_cpu(
    request: &selection::Request,
    prepared: PreparedOcrPageRaster,
    dpi: f64,
    attempt: u8,
    inherited_turn: Option<u16>,
    initial_diagnostics: Vec<OcrDiagnostic>,
    config: &PageRecognizeConfig,
    models: &ModelStore,
    page_threads: usize,
) -> Result<PageCpuOutcome, String> {
    let page_number = request.page_number;
    let plan = recognition::plan(&request.languages)?;
    let (raw_w, raw_h, raw_rgb) = prepared.into_rgb().map_err(|e| e.to_string())?;
    let (raw_rgb, blank) = evb_scan_cleanup::ocr::classify_ocr_paper(raw_w, raw_h, raw_rgb)
        .map_err(|e| e.to_string())?;
    let raw = OcrRaster::from_rgb(raw_w, raw_h, raw_rgb);

    let mut rendered_raster = match config.preprocessing_mode {
        Some(mode) => preprocess_raster(raw, page_number, dpi, mode),
        None => raw,
    };
    rendered_raster.compact_grayscale();

    let mut page_diagnostics = initial_diagnostics;
    let turn = if attempt == 0 {
        raster::detected_turn(&rendered_raster.detect_orientation())
    } else {
        inherited_turn
    };
    // Only the candidate is straightened. A rejected turn falls back to the
    // untouched raster. A half turn has the same baseline as upright print,
    // so check its orientation on straight lines before committing to it.
    let mut rotated = turn
        .filter(|&t| t != 180)
        .and_then(|t| rendered_raster.turned(t).map(|r| (t, r)));
    if !blank && config.preprocessing_mode != Some(OcrPreprocessingMode::Clean) {
        let budget = config.raster_bytes;
        let free = budget.saturating_sub(rendered_raster.pixels.as_slice().len() as u64);
        let stopped = || models.is_cancelled();
        if let Some((_, image)) = &mut rotated {
            if let Some(straight) = image.straightened(free, stopped)? {
                *image = straight;
            }
        } else if let Some(straight) = rendered_raster.straightened(budget, stopped)? {
            if turn.is_none() {
                rendered_raster = straight;
            } else if raster::detected_turn(&straight.detect_orientation()) != Some(180) {
                rotated = Some((0, straight));
            } else if 2 * straight.pixels.as_slice().len() as u64 <= free {
                rotated = straight.turned(180).map(|r| (180, r));
            }
        }
    }
    if turn == Some(180) && rotated.is_none() {
        rotated = rendered_raster.turned(180).map(|r| (180, r));
    }

    let is_syriac_latin =
        plan.passes.len() == 2 && plan.passes.iter().any(|p| p.script == Script::Latin);
    let mut pass_pages: Vec<Vec<Page>> = Vec::with_capacity(plan.passes.len());
    let mut syriac_reread: Option<(Page, Option<syriac::Region>)> = None;

    for (pass_idx, pass) in plan.passes.iter().enumerate() {
        let recognizer = models.recognizer_for(
            &pass.languages,
            &pass.models,
            dpi,
            &config.policy_options,
            config.quality,
            false,
        )?;
        let read = |image: &OcrRaster| {
            recognizer
                .recognize_page_borrowed_with_threads(image.as_ocr_image(), page_threads)
                .map(|reading| vec![reading.page])
        };
        let mut recognized = read(
            rotated
                .as_ref()
                .map_or(&rendered_raster, |(_, image)| image),
        )?;

        if attempt == 0 && pass_idx == 0 {
            if rotated.is_some() {
                let first = raster::readability(&recognized);
                if !first.clearly_readable() {
                    let upright = read(&rendered_raster)?;
                    if !first.beats(&raster::readability(&upright)) {
                        rotated = None;
                        recognized = upright;
                    }
                }
            } else if plan.passes.len() == 1 {
                let first = raster::horizontal_readability(&recognized);
                if first.may_be_upside_down() {
                    // Sparse print can fall outside both orientation crops. Only
                    // retry a single script, as the first may be a minority here,
                    // and score only horizontal lines so sideways blocks go to
                    // `sideways::doubtful` without turning the whole page.
                    if models.is_cancelled() {
                        return Err("the job was cancelled".into());
                    }
                    if let Some(turned) = rendered_raster.turned(180) {
                        match read(&turned) {
                            Ok(other) => {
                                let score = raster::horizontal_readability(&other);
                                if score.clearly_readable() && score.beats(&first) {
                                    rotated = Some((180, turned));
                                    recognized = other;
                                }
                            }
                            Err(error) if models.is_cancelled() => return Err(error),
                            Err(_) => {}
                        }
                    }
                }
            }
        }

        let active_raster = rotated
            .as_ref()
            .map_or(&rendered_raster, |(_, image)| image);
        if attempt == 0 && pass_idx == 0 {
            if let Some(lifted_dpi) =
                raster::upsample_dpi(dpi, &active_raster.policy_raster(), &recognized)
            {
                return Ok(PageCpuOutcome::NeedsUpsample {
                    lifted_dpi,
                    detected_turn: rotated
                        .as_ref()
                        .map(|(degrees, _)| *degrees)
                        .filter(|&t| t != 0),
                });
            }
        }

        if pass.script == Script::Syriac && is_syriac_latin {
            if let Some(page) = recognized.first() {
                if syriac::needs_reread(page) {
                    syriac_reread =
                        run_syriac_reread(page, active_raster, &recognizer, page_threads);
                }
            }
        }

        pass_pages.push(recognized);
    }

    let active_raster = rotated.map_or(rendered_raster, |(_, image)| image);
    let mut pages: Vec<Page>;
    let mut edits = Edits::new();

    if plan.passes.len() == 1 {
        pages = pass_pages.remove(0);
        let pass = &plan.passes[0];
        if recognition::can_read_early_print(&request.languages)
            && early::signature(pages.iter().flat_map(Page::words).map(|w| w.text.as_str()))
        {
            if !models.early_print_ready(&pass.languages) {
                return Ok(PageCpuOutcome::NeedsEarlyPrint(Box::new(
                    EarlyPrintResume {
                        blank,
                        active_raster,
                        pages,
                        dpi,
                        page_diagnostics,
                        languages: pass.languages.clone(),
                        ordered_models: pass.models.clone(),
                    },
                )));
            }
            match read_early_print(
                &active_raster,
                dpi,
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
    } else {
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
        pages = fusion::fuse(&readings);
        if let Some((alternate, region)) = syriac_reread {
            if let Some(first_page) = pages.first_mut() {
                syriac::apply(first_page, &alternate, region);
            }
        }
    }

    finalize_page_checkpoint(
        request,
        blank,
        &active_raster,
        &plan,
        dpi,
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
        resume.blank,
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
    blank: bool,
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

    let empty = pages.iter().flat_map(Page::words).next().is_none();
    let mut isolated = empty;
    let top = if empty {
        Some(0)
    } else if edits.is_empty() && request.painted_text_boxes.is_empty() && !request.partly_readable
    {
        below_heading(&pages, active_raster.height)
    } else {
        None
    };
    if let Some(top) = top {
        // This reading can only add text below the words already found.
        if let Ok(Some(found)) =
            read_lone_characters(active_raster, top, plan, dpi, config, models, page_threads)
        {
            if empty {
                pages.clear();
            }
            pages.push(found);
            isolated = true;
        } else if models.is_cancelled() {
            return Err("the job was cancelled".into());
        }
    }

    // Keep the single-block reading in row order. On isolated characters the
    // layout model can invent figures or spanning cells across those rows.
    let layout_analysis = (!isolated).then(|| active_raster.analyze_layout());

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

    if request.picture_only {
        built_layer.filter_picture_lines();
    }
    let Some(final_layer) = built_layer.into_replacement() else {
        page_diagnostics.push(OcrDiagnostic {
            code: OcrDiagnosticCode::NoTextRecognized,
            severity: if blank {
                OcrDiagnosticSeverity::Info
            } else {
                OcrDiagnosticSeverity::Warning
            },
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
    if mean_confidence.is_some_and(|mean| mean < SURE) {
        page_diagnostics.push(OcrDiagnostic {
            code: OcrDiagnosticCode::LowConfidence,
            severity: OcrDiagnosticSeverity::Info,
            page_number: Some(page_number),
            message: "The recognized text of the page may be wrong".into(),
        });
    }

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

/// Mask only the heading itself. Even a tall title may sit close to row one.
fn below_heading(pages: &[Page], height: usize) -> Option<usize> {
    let mut bottom = 0.;
    for (i, line) in pages.iter().flat_map(Page::lines).enumerate() {
        if i >= 2
            || line.bbox[3] > height as f64 / 4.
            || !line
                .words
                .iter()
                .any(|w| w.text.chars().any(char::is_alphabetic))
        {
            return None;
        }
        for word in &line.words {
            bottom = f64::max(bottom, word.bbox[3]);
        }
    }
    let top = bottom.ceil() as usize;
    (0 < top && top < height).then_some(top)
}

/// For a headed page demand equally spaced bands of ink on both axes before
/// reading, then exactly one sure digit per intersection, in reading order.
fn digit_grid(raster: &OcrRaster, top: usize) -> Option<[Vec<(usize, usize)>; 2]> {
    fn bands(ink: &[bool]) -> Option<Vec<(usize, usize)>> {
        let mut ranges = Vec::new();
        let mut start = None;
        for (i, &dark) in ink.iter().chain([&false]).enumerate() {
            if dark {
                start.get_or_insert(i);
            } else if let Some(left) = start.take() {
                ranges.push((left, i));
            }
        }
        if ranges.len() < 3 {
            return None;
        }
        let center = |(l, r)| (l + r) as f64 / 2.;
        let step = (center(*ranges.last()?) - center(ranges[0])) / (ranges.len() - 1) as f64;
        ranges
            .iter()
            .enumerate()
            .all(|(i, &band)| {
                band.1 - band.0 >= 3
                    && (band.1 - band.0) as f64 <= step / 2.
                    && (center(band) - center(ranges[0]) - i as f64 * step).abs() <= step / 8.
            })
            .then_some(ranges)
    }
    let mut x = vec![false; raster.width];
    let mut y = vec![false; raster.height];
    let channels = raster.pixels.channels();
    let pixels = raster.pixels.as_slice();
    for (i, pixel) in pixels.chunks_exact(channels).enumerate() {
        if pixel.iter().all(|&v| v < 128) {
            x[i % raster.width] = true;
            y[i / raster.width] = true;
        }
    }
    let cols = bands(&x)?;
    let rows = bands(&y)?;
    let (first, end) = rows[0];
    // There must be a real blank gap after removing the rules.
    if first < top + (end - first) / 2 {
        return None;
    }
    for &(t, b) in &rows {
        for &(l, r) in &cols {
            if !(t..b).any(|y| {
                let row = y * raster.width;
                pixels[(row + l) * channels..(row + r) * channels]
                    .chunks_exact(channels)
                    .any(|p| p.iter().all(|&v| v < 128))
            }) {
                return None;
            }
        }
    }
    Some([rows, cols])
}

/// Second reading of an otherwise empty page. Automatic page layout
/// needs neighbouring characters to see a line of text, so a table of single
/// digits looks empty to it. Reading the page as one block finds them, but also
/// finds "text" in specks and pictures, so the reading counts only as a whole.
fn read_lone_characters(
    raster: &OcrRaster,
    top: usize,
    plan: &recognition::Plan,
    dpi: f64,
    config: &PageRecognizeConfig,
    models: &ModelStore,
    page_threads: usize,
) -> Result<Option<Page>, String> {
    const SINGLE_BLOCK: u8 = 6;
    if config.policy_options.page_segmentation_mode.is_some() {
        return Ok(None);
    }
    let options = PolicyOptions {
        page_segmentation_mode: Some(SINGLE_BLOCK),
        ..config.policy_options.clone()
    };
    // In one block the rules of a table join its cells.
    let Some(raster) = raster.without_rules(dpi, top) else {
        return Ok(None);
    };
    let grid = if top == 0 {
        None
    } else if let Some(grid) = digit_grid(&raster, top) {
        Some(grid)
    } else {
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
        let complete = match &grid {
            None => certain(&page),
            Some([rows, cols]) => {
                let cells = rows
                    .iter()
                    .flat_map(|&row| cols.iter().map(move |&col| (row, col)));
                page.words().count() == rows.len() * cols.len()
                    && page.words().zip(cells).all(|(word, ((t, b), (l, r)))| {
                        let [left, top, right, bottom] = word.bbox;
                        word.confidence >= SURE
                            && matches!(word.text.as_bytes(), [b'0'..=b'9'])
                            && (l as f64..r as f64).contains(&((left + right) / 2.))
                            && (t as f64..b as f64).contains(&((top + bottom) / 2.))
                    })
            }
        };
        if complete {
            return Ok(Some(page));
        }
    }
    Ok(None)
}

/// A word is sure from here on. A page whose words lie below on average had 6 to 99 % wrong characters
/// on the public test pages, and no page with fewer wrong ones lay below.
const SURE: f64 = 75.;

/// Whether nearly every word of a doubtful reading is a sure one.
fn certain(page: &Page) -> bool {
    let (mut words, mut sure) = (0, 0);
    for word in page.words() {
        words += 1;
        sure +=
            usize::from(word.confidence >= SURE && word.text.chars().any(char::is_alphanumeric));
    }
    words >= 3 && sure * 10 >= words * 9
}

#[test]
fn a_failed_optional_read_can_finish_an_empty_page_unless_cancelled() {
    let request = selection::Request {
        page_number: 1,
        languages: vec!["ara".into()],
        ..Default::default()
    };
    let plan = recognition::plan(&request.languages).unwrap();
    let config = PageRecognizeConfig {
        raster_bytes: 0,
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
            false,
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
