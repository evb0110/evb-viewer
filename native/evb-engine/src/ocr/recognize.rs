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
    selection, syriac,
    tables::{self, Assignment},
    Edits, Page, Script,
};
use evb_pdf_page_ops::ocr_job::{validate_layer_json, PreparedOcrPageRaster};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, RwLock},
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

/// Thread-safe cache of model bytes, warm `evb_ocr::Recognizer` instances,
/// fusion lexicons, and early-print dictionaries shared across worker lanes.
pub(crate) struct ModelStore {
    raw: HashMap<String, Arc<Vec<u8>>>,
    recognizers: RwLock<HashMap<RecognizerKey, Arc<Recognizer>>>,
    lexicons: RwLock<HashMap<String, Option<Arc<HashSet<String>>>>>,
    early_dicts: RwLock<HashMap<Vec<String>, Arc<early::Dictionary>>>,
}

impl ModelStore {
    pub(crate) fn new(raw: HashMap<String, Arc<Vec<u8>>>) -> Self {
        Self {
            raw,
            recognizers: RwLock::new(HashMap::new()),
            lexicons: RwLock::new(HashMap::new()),
            early_dicts: RwLock::new(HashMap::new()),
        }
    }

    fn model_bytes(&self, code: &str) -> Result<&[u8], String> {
        self.raw
            .get(code)
            .map(|bytes| bytes.as_slice())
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
            let bytes = self.model_bytes(code)?;
            loaded.push(Model::from_bytes(code, bytes)?);
        }
        let recognizer = Arc::new(Recognizer::new(
            loaded,
            RecognizerOptions {
                dpi: dpi_i32,
                psm: psm_i32,
                quality: ocr_quality,
                characters,
            },
        )?);
        let mut cache = self.recognizers.write().expect("recognizer lock poisoned");
        if cache.len() >= MAX_CACHED_RECOGNIZERS {
            cache.clear();
        }
        Ok(cache.entry(key).or_insert(recognizer).clone())
    }

    fn model_lexicon(&self, code: &str) -> Option<Arc<HashSet<String>>> {
        if let Some(cached) = self
            .lexicons
            .read()
            .expect("lexicon lock poisoned")
            .get(code)
            .cloned()
        {
            return cached;
        }
        let loaded = self
            .raw
            .get(code)
            .and_then(|bytes| evb_ocr::read_lexicon(bytes))
            .map(Arc::new);
        let mut cache = self.lexicons.write().expect("lexicon lock poisoned");
        cache.entry(code.to_owned()).or_insert(loaded).clone()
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
            let bytes = self.model_bytes(model_code)?;
            if let Some(list) = evb_ocr::read_word_list(bytes) {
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

pub(crate) enum PageCpuOutcome {
    Done(Box<OcrCheckpoint>),
    NeedsUpsample {
        lifted_dpi: f64,
        detected_turn: Option<u16>,
    },
}

pub(crate) fn recognize_page_cpu(
    request: &selection::Request,
    prepared: PreparedOcrPageRaster,
    dpi: f64,
    attempt: u8,
    inherited_turn: Option<u16>,
    initial_diagnostics: Vec<OcrDiagnostic>,
    config: &PageRecognizeConfig,
    models: &ModelStore,
) -> Result<PageCpuOutcome, String> {
    let page_number = request.page_number;
    let plan = recognition::plan(&request.languages)?;
    let (raw_w, raw_h, raw_rgb) = prepared.into_rgb().map_err(|e| e.to_string())?;
    let raw = OcrRaster::from_rgb(raw_w, raw_h, raw_rgb);

    let rendered_raster = match config.preprocessing_mode {
        Some(mode) => preprocess_raster(raw, page_number, dpi, mode),
        None => raw,
    };

    let mut page_diagnostics = initial_diagnostics;
    let mut detected_turn: Option<u16> = None;
    let mut rotated_raster: Option<OcrRaster> = None;

    if attempt == 0 {
        let prediction = rendered_raster.detect_orientation();
        if let Some(turn) = raster::detected_turn(&prediction) {
            if let Some(rotated) = rendered_raster.turned(turn) {
                detected_turn = Some(turn);
                rotated_raster = Some(rotated);
            }
        }
    } else if let Some(turn) = inherited_turn {
        if let Some(rotated) = rendered_raster.turned(turn) {
            detected_turn = Some(turn);
            rotated_raster = Some(rotated);
        }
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
        let active_raster = rotated_raster.as_ref().unwrap_or(&rendered_raster);
        let mut recognized = vec![
            recognizer
                .recognize_page(active_raster.to_ocr_image())?
                .page,
        ];

        // Verify orientation turn against upright recognition when not clearly readable.
        if attempt == 0 && pass_idx == 0 && detected_turn.is_some() {
            let rotated_score = raster::readability(&recognized);
            if !rotated_score.clearly_readable() {
                let upright = vec![
                    recognizer
                        .recognize_page(rendered_raster.to_ocr_image())?
                        .page,
                ];
                let upright_score = raster::readability(&upright);
                if !rotated_score.beats(&upright_score) {
                    detected_turn = None;
                    rotated_raster = None;
                    recognized = upright;
                }
            }
        }

        let active_raster = rotated_raster.as_ref().unwrap_or(&rendered_raster);
        if attempt == 0 && pass_idx == 0 {
            if let Some(lifted_dpi) =
                raster::upsample_dpi(dpi, &active_raster.policy_raster(), &recognized)
            {
                return Ok(PageCpuOutcome::NeedsUpsample {
                    lifted_dpi,
                    detected_turn,
                });
            }
        }

        if pass.script == Script::Syriac && is_syriac_latin {
            if let Some(page) = recognized.first() {
                if syriac::needs_reread(page) {
                    syriac_reread = run_syriac_reread(page, active_raster, &recognizer);
                }
            }
        }

        pass_pages.push(recognized);
    }

    let active_raster = rotated_raster.as_ref().unwrap_or(&rendered_raster);
    let mut pages: Vec<Page>;
    let mut edits = Edits::new();

    if plan.passes.len() == 1 {
        pages = pass_pages.remove(0);
        let pass = &plan.passes[0];
        if recognition::can_read_early_print(&request.languages)
            && early::signature(pages.iter().flat_map(Page::words).map(|w| w.text.as_str()))
        {
            match read_early_print(
                active_raster,
                dpi,
                &pass.languages,
                &pass.models,
                &pages,
                config,
                models,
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

    if let Some(diagnostic) = &active_raster.diagnostic {
        page_diagnostics.push(diagnostic.clone());
    }

    let has_words = pages.iter().flat_map(Page::words).next().is_some();
    let layout_analysis = has_words.then(|| active_raster.analyze_layout());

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
                    recognize_column_crop(active_raster, left_box, &plan, dpi, config, models),
                    recognize_column_crop(active_raster, right_box, &plan, dpi, config, models),
                ) {
                    layout::replace_columns(
                        &mut pages,
                        left_pages,
                        right_pages,
                        gutter,
                        active_raster.width as f64,
                        active_raster.height as f64,
                    );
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
) -> Option<(Page, Option<syriac::Region>)> {
    if let Some(crop_rect) = syriac::crop(syriac_page) {
        if let Some(cropped) = raster.crop(crop_rect) {
            if let Ok(rec) = recognizer.recognize_page(cropped.raster.reduce_four_fifths()) {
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
    recognizer
        .recognize_page(raster.reduce_four_fifths())
        .ok()
        .map(|rec| (rec.page, None))
}

fn read_early_print(
    raster: &OcrRaster,
    dpi: f64,
    languages: &[String],
    ordered_models: &[String],
    initial_pages: &[Page],
    config: &PageRecognizeConfig,
    models: &ModelStore,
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
    let long_s = long_s_rec.recognize_page(raster.to_ocr_image())?;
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
    let base = base_rec.recognize_page(raster.to_ocr_image())?;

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
        let fra = fra_rec.recognize_page(raster.to_ocr_image())?;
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

fn recognize_column_crop(
    raster: &OcrRaster,
    crop_box: [f64; 4],
    plan: &recognition::Plan,
    dpi: f64,
    config: &PageRecognizeConfig,
    models: &ModelStore,
) -> Result<Option<Vec<Page>>, String> {
    let Some(cropped) = raster.crop(crop_box) else {
        return Ok(None);
    };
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
        let result = rec.recognize_page(cropped.raster.to_ocr_image())?;
        crop_pass_pages.push(vec![result.page]);
    }
    let mut pages = if crop_pass_pages.len() == 1 {
        crop_pass_pages.remove(0)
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
        fusion::fuse(&readings)
    };
    layout::offset(&mut pages, cropped.left, cropped.top);
    Ok(Some(pages))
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
