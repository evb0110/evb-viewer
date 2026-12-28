//! Scan detection and export over an immutable host snapshot.
mod convert;
mod export;
pub use convert::convert;
mod detect;
mod order;
mod policy;
mod source;
mod stamp;
mod warnings;
pub use detect::detect;

use serde::{Deserialize, Serialize};
use serde_json::Value;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const WINDOW: usize = 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DetectOptions {
    #[cfg_attr(feature = "bindings", ts(type = "object"))]
    pub settings: Value,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "kebab-case")]
pub enum PreviewStage {
    Raw,
    Cleaned,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ConvertOptions {
    #[cfg_attr(feature = "bindings", ts(type = "object"))]
    pub settings: Value,
    #[serde(default)]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub pages: Option<Vec<u32>>,
    #[serde(default)]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub range: Option<[u32; 2]>,
    #[serde(default)]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub detection: Option<bool>,
    #[serde(default)]
    #[cfg_attr(feature = "bindings", ts(optional, type = "object"))]
    pub review: Option<Value>,
    #[serde(default)]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub preview: Option<u32>,
    #[serde(default)]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub preview_stage: Option<PreviewStage>,
    #[serde(default)]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub preview_dpi: Option<u32>,
    #[serde(default)]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub diagnostics: Option<bool>,
    #[serde(default)]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub diagnostic_mask_pages: Option<Vec<u32>>,
    #[serde(default)]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub calibrate: Option<bool>,
}
#[derive(Default, Debug, Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "bindings", ts(rename = "ScanReport"))]
pub struct Report {
    pub page_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub summary: Option<Summary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub preview: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub resolved_plan_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub placement_anchor_summary: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub placement_anchors: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub matched_size_review: Option<Value>,
    pub output_mappings: Vec<Value>,
    pub per_page_stream_sizes: Vec<Value>,
}
#[derive(Default, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "bindings", ts(rename = "ScanSummary"))]
pub struct Summary {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub source_text_omission: Option<Value>,
    // Source pages with annotations their outputs do not show in full, as
    // `{count, pages}` with at most 20 pages listed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub annotations_outside_crop: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub flattening_skipped: Option<Value>,
    pub input_pages: u32,
    pub output_pages: u32,
    pub spreads_split: u32,
    pub offcuts_discarded: u32,
    pub deskew_skipped: u32,
    pub crop_skipped: u32,
    pub excluded_pages: u32,
    pub blank_pages_skipped: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub accessibility_tags_removed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub signed_source: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bindings", ts(optional))]
    pub omitted_attachments: Option<Vec<String>>,
    pub warnings: Vec<String>,
    pub warning_events: Vec<Value>,
}
mod anchors;
