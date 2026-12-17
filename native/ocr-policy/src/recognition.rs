use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Script {
    Latin,
    Greek,
    Cyrillic,
    Georgian,
    Arabic,
    Hebrew,
    Syriac,
}

impl Script {
    pub fn language(code: &str) -> Option<Self> {
        use Script::*;
        Some(match code {
            "eng" | "fra" | "spa" | "por" | "ita" | "nld" | "deu" | "pol" | "ces" | "slk"
            | "hun" | "ron" | "swe" | "dan" | "nor" | "fin" | "hrv" | "ind" | "vie" | "lat"
            | "tur" | "kmr" | "lit" | "lav" | "isl" | "sqi" => Latin,
            "ell" | "grc" => Greek,
            "rus" | "ukr" | "bul" | "srp" => Cyrillic,
            "kat" => Georgian,
            "ara" => Arabic,
            "heb" => Hebrew,
            "syr" => Syriac,
            _ => return None,
        })
    }

    pub fn direction(self) -> Direction {
        match self {
            Self::Arabic | Self::Hebrew | Self::Syriac => Direction::Rtl,
            _ => Direction::Ltr,
        }
    }

    pub fn of(c: char) -> Option<Self> {
        use UnicodeScriptId as U;
        if !letter(c) {
            return None;
        }
        Some(match c.script() {
            U::Latin => Self::Latin,
            U::Greek => Self::Greek,
            U::Cyrillic => Self::Cyrillic,
            U::Georgian => Self::Georgian,
            U::Arabic => Self::Arabic,
            U::Hebrew => Self::Hebrew,
            U::Syriac => Self::Syriac,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Pass {
    pub script: Script,
    pub languages: Vec<String>,
    pub models: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub primary_language: String,
    pub primary_direction: Direction,
    pub passes: Vec<Pass>,
}

fn add_model(models: &mut Vec<String>, code: &str) {
    if !models.iter().any(|x| x == code) {
        models.push(code.into());
        if code == "ell" {
            add_model(models, "grc")
        }
    }
}

/// Group in first-selection order. A model already mounted by an earlier
/// language in its script does not get a second pass or extra weight.
pub fn plan(selected: &[String]) -> Result<Plan, String> {
    let mut passes: Vec<Pass> = vec![];
    for code in selected {
        let script =
            Script::language(code).ok_or_else(|| format!("Unsupported OCR language: {code}"))?;
        let i = passes
            .iter()
            .position(|p| p.script == script)
            .unwrap_or_else(|| {
                passes.push(Pass {
                    script,
                    languages: vec![],
                    models: vec![],
                });
                passes.len() - 1
            });
        let p = &mut passes[i];
        if !p.models.contains(code) {
            p.languages.push(code.clone());
            add_model(&mut p.models, code)
        }
    }
    let first = passes
        .first()
        .ok_or("Choose an OCR language to recognize")?;
    Ok(Plan {
        primary_language: first.languages[0].clone(),
        primary_direction: first.script.direction(),
        passes,
    })
}

pub fn can_read_early_print(languages: &[String]) -> bool {
    !languages.is_empty()
        && languages
            .iter()
            .all(|c| Script::language(c) == Some(Script::Latin))
}

pub type Variable = (&'static str, &'static str);
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanguageConfig {
    pub ordered_languages: Vec<String>,
    pub init_variables: Vec<Variable>,
    pub has_rtl: bool,
}

pub fn language_config(languages: &[String], preserve: bool) -> LanguageConfig {
    let mut ordered_languages = vec![];
    for c in languages {
        if !c.is_empty() && !ordered_languages.contains(c) {
            ordered_languages.push(c.clone())
        }
    }
    if ordered_languages.iter().any(|c| c == "srp") {
        ordered_languages.push("~srp_latn".into())
    }
    let has_rtl = ordered_languages
        .iter()
        .any(|c| Script::language(c).is_some_and(|s| s.direction() == Direction::Rtl));
    let mut init_variables = vec![];
    if !has_rtl {
        init_variables.extend([
            ("preserve_interword_spaces", "1"),
            ("textord_words_default_minspace", "0.3"),
            ("textord_words_min_minspace", "0.2"),
            ("tosp_fuzzy_space_factor", "0.5"),
            ("tosp_min_sane_kn_sp", "1.2"),
            ("tosp_kern_gap_factor1", "1.5"),
            ("tosp_kern_gap_factor2", "1.0"),
        ]);
        if !preserve {
            init_variables.extend([("load_system_dawg", "0"), ("load_freq_dawg", "0")])
        }
    }
    LanguageConfig {
        ordered_languages,
        init_variables,
        has_rtl,
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    pub quality_profile: Option<String>,
    pub page_segmentation_mode: Option<u8>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recipe {
    pub languages: Vec<String>,
    pub models: Vec<String>,
    pub init_variables: Vec<Variable>,
    pub runtime: Settings,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub dpi: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub psm: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thresholding_method: Option<&'static str>,
    #[serde(rename = "hocrCharBoxes")]
    pub characters: bool,
}

impl Settings {
    pub fn sauvola(&self, bilevel: bool) -> bool {
        !bilevel && self.thresholding_method.is_some()
    }
}

/// Resolve settings for a single script pass or an early-print reread.
/// Model loading uses `models`, recognition order uses `languages`.
pub fn recipe(
    codes: &[String],
    dpi: f64,
    options: &Options,
    characters: bool,
) -> Result<Recipe, &'static str> {
    let psm = options.page_segmentation_mode;
    if !matches!(psm, None | Some(3..=11 | 13)) {
        return Err("Unsupported OCR page segmentation mode");
    }
    let quality = options.quality_profile.as_deref();
    let LanguageConfig {
        ordered_languages: languages,
        mut init_variables,
        ..
    } = language_config(codes, quality == Some("accurate"));
    if characters {
        init_variables.push(("lstm_choice_mode", "2"))
    }
    let mut models = vec![];
    for c in &languages {
        if !c.starts_with('~') {
            add_model(&mut models, c)
        }
    }
    models.sort();
    Ok(Recipe {
        languages,
        models,
        init_variables,
        runtime: Settings {
            dpi,
            psm,
            characters,
            thresholding_method: (quality == Some("poor-scan")).then_some("sauvola"),
        },
    })
}
