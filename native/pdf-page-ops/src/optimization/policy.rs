use serde::{Deserialize, Serialize};

pub use crate::inspect_optimize::OptimizePreset;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum OptimizeMode {
    Lossless,
    Lossy,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum OptimizeColor {
    Original,
    Grayscale,
    BlackAndWhite,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum OptimizeScope {
    All,
    EmbeddedImagesOnly,
}

// A missing cap inherits the preset. Explicit null means keep source resolution.
fn read_cap<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<f64>>, D::Error> {
    Option::<f64>::deserialize(d).map(Some)
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "bindings", ts(optional_fields))]
pub struct OptimizeOverrides {
    pub mode: Option<OptimizeMode>,
    #[serde(
        default,
        deserialize_with = "read_cap",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_dpi: Option<Option<f64>>,
    pub jpeg_quality: Option<f64>,
    pub image_scale: Option<f64>,
    pub color_mode: Option<OptimizeColor>,
    pub scope: Option<OptimizeScope>,
    pub recompress_flate_images: Option<bool>,
    pub lossless_image_optimization: Option<bool>,
    pub strip_thumbnails: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "bindings", ts(optional_fields))]
pub struct OptimizeOptions {
    pub preset: OptimizePreset,
    pub settings: Option<OptimizeOverrides>,
    pub remove_pdfa: Option<bool>,
    /// Original document bytes when the supplied input is a repaired copy.
    /// Only the smaller-than-original comparison uses this value.
    pub comparison_bytes: Option<u64>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize, PartialEq))]
#[serde(rename_all = "camelCase")]
pub(super) struct Settings {
    pub mode: OptimizeMode,
    pub max_dpi: Option<u32>,
    pub jpeg_quality: u8,
    pub image_scale: f64,
    pub color_mode: OptimizeColor,
    pub scope: OptimizeScope,
    pub recompress_flate_images: bool,
    pub lossless_image_optimization: bool,
    pub strip_thumbnails: bool,
}

impl OptimizeOptions {
    pub(super) fn resolve(&self) -> Settings {
        use OptimizePreset::*;
        let overrides = self.settings.clone().unwrap_or_default();
        let base_lossless = self.preset == Lossless
            || (self.preset == Custom && overrides.mode == Some(OptimizeMode::Lossless));
        let (cap, quality, color) = match self.preset {
            BalancedScanned => (200, 72, OptimizeColor::Original),
            SmallScanned => (150, 58, OptimizeColor::Grayscale),
            BlackAndWhite => (300, 65, OptimizeColor::BlackAndWhite),
            Lossless | HighQuality | Custom => (300, 78, OptimizeColor::Original),
        };
        let mode = overrides.mode.unwrap_or(if base_lossless {
            OptimizeMode::Lossless
        } else {
            OptimizeMode::Lossy
        });
        let lossy = mode == OptimizeMode::Lossy;
        Settings {
            mode,
            max_dpi: if lossy {
                overrides
                    .max_dpi
                    .unwrap_or((!base_lossless).then_some(f64::from(cap)))
                    .map(|v| v.round().clamp(72., 600.) as u32)
            } else {
                None
            },
            jpeg_quality: overrides
                .jpeg_quality
                .unwrap_or(f64::from(quality))
                .round()
                .clamp(30., 95.) as u8,
            image_scale: if lossy {
                ((overrides.image_scale.unwrap_or(1.) * 100.).round() / 100.).clamp(0.25, 1.)
            } else {
                1.
            },
            color_mode: if lossy {
                overrides.color_mode.unwrap_or(color)
            } else {
                OptimizeColor::Original
            },
            scope: overrides.scope.unwrap_or(OptimizeScope::All),
            recompress_flate_images: lossy
                && overrides.recompress_flate_images.unwrap_or(!base_lossless),
            lossless_image_optimization: overrides.lossless_image_optimization.unwrap_or(true),
            strip_thumbnails: overrides.strip_thumbnails.unwrap_or(false),
        }
    }
}

impl Settings {
    pub(super) fn raster(&self) -> bool {
        self.mode == OptimizeMode::Lossy && self.scope == OptimizeScope::All
    }

    pub(super) fn dpi(&self, source: Option<f64>, direct: bool) -> Option<u32> {
        let cap = self.max_dpi.map(f64::from);
        if !self.raster()
            || (direct
                && self.color_mode != OptimizeColor::BlackAndWhite
                && self.recompress_flate_images
                && cap.is_none_or(|c| source.is_some_and(|s| s <= c * 1.2)))
        {
            return None;
        }
        let measured = source.filter(|s| *s > 0.).map(|s| s * self.image_scale);
        let dpi = match (measured, cap) {
            (Some(s), Some(c)) => s.min(c),
            (s, c) => s.or(c)?,
        };
        (dpi >= 1.).then_some(dpi as u32)
    }
}

pub(super) fn refusal(
    signed: bool,
    encrypted: bool,
    pdfa: Option<&str>,
    xfa: bool,
    remove_pdfa: bool,
) -> Option<String> {
    let kind = if signed {
        "signed"
    } else if encrypted {
        "encrypted"
    } else if let Some(level) = pdfa.filter(|_| !remove_pdfa) {
        level
    } else if xfa {
        "XFA"
    } else {
        return None;
    };
    Some(format!("{kind} PDF"))
}
