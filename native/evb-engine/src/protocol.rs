use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub inputs: Vec<String>,
    pub scratch: String,
    pub job: Job,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub cores: Option<usize>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub memory_mb: Option<usize>,
    #[cfg_attr(test, ts(optional))]
    pub total_mb: Option<usize>,
    // Optional write allowance for speculative conversion. Outside job identity.
    #[cfg(not(target_family = "wasm"))]
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub scratch_limit: Option<usize>,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(
    tag = "kind",
    content = "options",
    rename_all = "kebab-case",
    deny_unknown_fields
)]
pub enum Job {
    DjvuToPdf(DjvuOptions),
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    DjvuRead(crate::djvu_read::DjvuReadOptions),
    Fingerprint,
    Ocr(crate::ocr::OcrOptions),
    #[cfg(not(target_family = "wasm"))]
    OcrPages(crate::ocr::OcrOptions),
    #[cfg(not(target_family = "wasm"))]
    OcrWrite(crate::ocr::OcrWriteOptions),
    #[cfg(not(target_family = "wasm"))]
    OcrLanguage([u32; 2]),
    #[cfg(not(target_family = "wasm"))]
    OcrScanLanguage([u32; 2]),
    Optimize(evb_pdf_page_ops::optimization::OptimizeOptions),
    PdfOperation(PdfOptions),
    ScanDetect(evb_scan_job::DetectOptions),
    ScanConvert(evb_scan_job::ConvertOptions),
    PdfStructure(evb_pdf_page_ops::structure::Operation),
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    Search(evb_pdf_search::job::SearchTask),
    ImagesToPdf(ImageOptions),
    ImageExport(crate::image_export::ExportOptions),
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PdfOptions {
    pub operation: evb_pdf_page_ops::FileOperation,
    #[cfg_attr(test, ts(optional))]
    pub pages: Option<Vec<u32>>,
    #[cfg_attr(test, ts(optional))]
    pub after_page: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "unknown"))]
    pub payload: Option<Box<serde_json::value::RawValue>>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PdfReport {
    pub page_count: u32,
    pub bytes: u64,
    pub appended: bool,
    #[cfg_attr(test, ts(type = "unknown"))]
    pub data: Option<Box<serde_json::value::RawValue>>,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DjvuOptions {
    #[cfg_attr(test, ts(optional))]
    pub components: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub page_numbers: Option<Vec<u32>>,
    #[cfg_attr(test, ts(optional, type = "'direct' | 'auto' | 'compact-djvu-aware'"))]
    pub pdf_strategy: Option<evb_djvu::PdfStrategy>,
    #[cfg_attr(test, ts(optional))]
    pub subsample: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub preserve_bookmarks: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub report_source_text: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub max_output_bytes: Option<u64>,
    /// False for a job that will never be resumed. Absent means true.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub resumable: Option<bool>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DjvuReport {
    pub page_count: u32,
    #[cfg_attr(test, ts(type = "'direct' | 'compact-djvu-aware'"))]
    pub strategy: evb_djvu::PdfStrategy,
    pub source_text_not_preserved: bool,
    /// The DjVu's own page numbers.
    pub source_text_lost_pages: Vec<u32>,
    pub unresolved_bookmarks: u32,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageOptions {
    pub names: Vec<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub image_page_width_points: Option<f64>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub report_source_text: Option<bool>,
    /// Only counts the pages of the one input, or says why it cannot be combined.
    #[cfg_attr(test, ts(optional))]
    pub check_only: Option<bool>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Fingerprint {
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ImageReport {
    pub page_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub source_text_lost: Option<Vec<LostText>>,
    /// The inputs, counted from 0, whose list of attached files could not be read in full.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub damaged_attachments: Option<Vec<u32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub disabled_actions: Option<Vec<evb_pdf_page_ops::DisabledAction>>,
}

/// A DjVu among a job's inputs whose text the PDF does not hold in full.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct LostText {
    /// Its place among the inputs, from zero.
    pub input: u32,
    /// Its own page numbers.
    pub pages: Vec<u32>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "kind", content = "report", rename_all = "kebab-case")]
pub enum Outcome {
    DjvuToPdf(DjvuReport),
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    DjvuRead(crate::djvu_read::DjvuReadReport),
    Fingerprint(Fingerprint),
    Ocr(crate::ocr::OcrReport),
    #[cfg(not(target_family = "wasm"))]
    OcrPages(crate::ocr::OcrReport),
    #[cfg(not(target_family = "wasm"))]
    OcrWrite(crate::ocr::OcrReport),
    #[cfg(not(target_family = "wasm"))]
    OcrLanguage(crate::ocr::LanguageEvidence),
    #[cfg(not(target_family = "wasm"))]
    OcrScanLanguage(crate::ocr::LanguageEvidence),
    Optimize(evb_pdf_page_ops::optimization::Report),
    PdfOperation(PdfReport),
    ScanDetect(evb_scan_job::Report),
    ScanConvert(evb_scan_job::Report),
    PdfStructure(evb_pdf_page_ops::structure::Report),
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    Search(evb_pdf_search::job::SearchReport),
    ImagesToPdf(ImageReport),
    ImageExport(crate::image_export::ExportReport),
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct JobResult {
    pub output: Option<String>,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Event {
    Progress {
        completed: u32,
        total: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        phase: Option<&'static str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        page: Option<u32>,
        /// The input the phase, page and pages belong to, counted from 0.
        #[serde(skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        input: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        pages: Option<u32>,
    },
    Result {
        result: Box<JobResult>,
    },
    Error {
        code: String,
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, path::Path};
    use ts_rs::{Config, TypeVisitor, TS};

    #[test]
    fn ocr_typescript_declarations() {
        use crate::ocr::{OcrOptions, OcrReport};
        let cfg = Config::new().with_large_int("number");
        let opts_decl = OcrOptions::decl(&cfg);
        let report_decl = OcrReport::decl(&cfg);
        assert!(opts_decl.contains("selectOnly?: boolean"), "{opts_decl}");
        assert!(opts_decl.contains("models: Array<string>"), "{opts_decl}");
        assert!(
            report_decl.contains("neededModels: Array<string>"),
            "{report_decl}"
        );
        assert!(
            report_decl.contains("optionalModels: Array<string>"),
            "{report_decl}"
        );
    }

    #[test]
    fn generated_typescript() {
        struct Declarations(Config, BTreeMap<String, String>);
        impl TypeVisitor for Declarations {
            fn visit<T: TS + 'static + ?Sized>(&mut self) {
                if T::output_path().is_none() {
                    return;
                }
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    self.1.entry(T::ident(&self.0))
                {
                    entry.insert(T::decl(&self.0));
                    T::visit_dependencies(self);
                }
            }
        }
        let mut declarations =
            Declarations(Config::new().with_large_int("number"), BTreeMap::new());
        declarations.visit::<Request>();
        declarations.visit::<Event>();
        let mut generated =
            String::from("// Generated from evb-engine by the generated_typescript test.\n");
        for decl in declarations.1.values() {
            generated.push_str("\nexport ");
            for line in decl.lines() {
                generated.push_str(line.trim_end());
                generated.push('\n');
            }
        }
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/contracts/engine.generated.ts");
        if std::env::var("EVB_UPDATE_GENERATED").as_deref() == Ok("1") {
            std::fs::write(&path, &generated).unwrap();
        }
        assert_eq!(std::fs::read_to_string(path).unwrap_or_default(), generated);
    }
}

#[test]
fn cr2_desktop_save_request_keeps_sixty_four_level_payload_raw() {
    use serde_json::json;
    let mut items = Vec::new();
    for level in (0..64).rev() {
        items = vec![json!({"title":format!("Level {level}"),"pageIndex":0,"items":items})];
    }
    let payload = json!({"bookmarks":{"totalPages":1,"untitledLabel":"Untitled","items":items},"modifiedAt":"D:20261224000000Z"});
    let request = json!({"inputs":["book.pdf"],"scratch":"scratch","cores":1,"memoryMb":128,
        "job":{"kind":"pdf-operation","options":{"operation":"saveMutations","payload":payload}}});
    let bytes = serde_json::to_vec(&request).unwrap();
    let parsed: Request = serde_json::from_slice(&bytes).unwrap();
    let Job::PdfOperation(opts) = parsed.job else {
        panic!("wrong job")
    };
    let raw = opts.payload.unwrap();
    assert_eq!(raw.get(), serde_json::to_string(&payload).unwrap());
}
