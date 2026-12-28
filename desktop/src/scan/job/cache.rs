//! Only complete detections of the original file may follow its choices across a restart.
//! The record table stays byte-for-byte the engine's. Restore into fresh private job scratch,
//! then use the same page checks, calibration and size signatures as a live result.
use super::{Basis, Options, Records, read_records};
use crate::{
    jobs::Supervisor,
    preview_cache::hash_file,
    scan::preferences::{self, FileId},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};

const MAX_ENCODED: usize = 512 * 1024;
const MAX_EXPANDED: u64 = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Header {
    document: String,
    engine: String,
    detection: String,
    calibration: String,
    matched_size: String,
    report: Value,
}

pub(super) struct Cache<'a> {
    profile: &'a Path,
    file: FileId,
    document: String,
    engine: String,
    count: u32,
}

impl<'a> Cache<'a> {
    pub fn open(
        source: &'a super::DetectionSource,
        basis: &Basis,
        supervisor: &Supervisor,
    ) -> Option<Self> {
        let count = source.count;
        let file = &source.file;
        if count == 0
            || count as usize > preferences::DOCUMENT_MAX_PAGES
            || basis
                .file_revision
                .as_ref()
                .is_some_and(|revision| revision != &file.revision)
            || (basis.file_revision.is_none() && basis.copy_of.is_none())
        {
            return None;
        }
        let (file, document) =
            preferences::hash_unchanged(&basis.input, file, source.sha256.as_ref(), None)?;
        Some(Self {
            profile: &source.profile,
            file,
            document,
            engine: hash_file(supervisor.engine()).ok()?,
            count,
        })
    }

    fn unchanged(&self, basis: &Basis) -> bool {
        preferences::hash_unchanged(&basis.input, &self.file, Some(&self.document), None).is_some()
    }

    pub fn restore(
        &self,
        supervisor: &Supervisor,
        basis: &Basis,
        options: &Options,
    ) -> Option<Records> {
        let data = preferences::detection(self.profile, &self.document)?;
        if data.len() > MAX_ENCODED {
            return None;
        }
        let bytes = STANDARD.decode(data).ok()?;
        let mut decoded = Vec::new();
        ZlibDecoder::new(bytes.as_slice())
            .take(MAX_EXPANDED + 1)
            .read_to_end(&mut decoded)
            .ok()?;
        if decoded.len() as u64 > MAX_EXPANDED {
            return None;
        }
        let split = decoded.iter().position(|byte| *byte == b'\n')?;
        let header: Header = serde_json::from_slice(&decoded[..split]).ok()?;
        if header.document != self.document
            || header.engine != self.engine
            || header.detection != options.detection_signature()
            || header.report["pageCount"].as_u64()? != u64::from(self.count)
        {
            return None;
        }
        let output = supervisor.restore_output(&decoded[split + 1..]).ok()?;
        let (pages, book_order) = read_records(&output.path, self.count).ok()?;
        self.unchanged(basis).then(|| Records {
            book_order,
            output,
            basis: basis.clone(),
            detection: header.detection,
            calibration: header.calibration,
            summary: header.report["placementAnchorSummary"].clone(),
            matched_size: Records::size_from_report(&header.report, header.matched_size),
            pages,
        })
    }

    pub fn keep(&self, records: &Records, report: Value, size_signature: String) -> Option<()> {
        if records.pages.len() != self.count as usize || !self.unchanged(&records.basis) {
            return None;
        }
        let file = File::open(records.path()).ok()?;
        let length = file.metadata().ok()?.len();
        if length > MAX_EXPANDED {
            return None;
        }
        let header = serde_json::to_vec(&Header {
            document: self.document.clone(),
            engine: self.engine.clone(),
            detection: records.detection.clone(),
            calibration: records.calibration.clone(),
            matched_size: size_signature,
            report,
        })
        .ok()?;
        if header.len() as u64 + 1 + length > MAX_EXPANDED {
            return None;
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&header).ok()?;
        encoder.write_all(b"\n").ok()?;
        if std::io::copy(&mut file.take(length), &mut encoder).ok()? != length {
            return None;
        }
        let data = encoder.finish().ok()?;
        if data.len() > MAX_ENCODED / 4 * 3 {
            return None;
        }
        preferences::keep_detection(self.profile, &self.document, STANDARD.encode(data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{engine, jobs, scan::job};
    use serde_json::json;
    use std::fs;

    #[test]
    fn restart_reuses_only_the_same_book_detector_and_settings() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        let engine = profile.join("detector");
        fs::write(&engine, b"one").unwrap();
        let supervisor = || {
            Supervisor::new(jobs::Config {
                engine: engine.clone(),
                root: profile.join("scratch"),
                max_running: 1,
                inactivity_timeout: jobs::DEFAULT_INACTIVITY_TIMEOUT,
            })
        };
        let input = profile.join("input.pdf");
        fs::write(&input, b"first").unwrap();
        let mut basis = Basis {
            file_revision: Some(engine::file_revision(&input).unwrap()),
            input,
            generation: 1,
            copy_of: None,
        };
        let source = |basis: &Basis, count| job::DetectionSource {
            profile: profile.to_owned(),
            count,
            file: FileId::of(&basis.input).unwrap(),
            sha256: None,
        };
        let options = Options {
            match_page_size: true,
            ..Options::default()
        };
        let gray = Options {
            output_mode: job::OutputMode::Grayscale,
            ..options.clone()
        };
        let record = br#"{"pageNumber":1,"classification":"two-page-spread","confidence":0.9,"bookReadingOrder":"rtl"}"#;
        let mut bytes = 16_u64.to_le_bytes().to_vec();
        bytes.extend((16 + record.len() as u64).to_le_bytes());
        bytes.extend(record);
        {
            let first = supervisor();
            let file = source(&basis, 1);
            let cache = Cache::open(&file, &basis, &first).unwrap();
            let mut records = Records::for_test(
                &profile.join("scratch"),
                basis.clone(),
                options.detection_signature(),
                Vec::new(),
            );
            fs::write(records.path(), &bytes).unwrap();
            records.pages = read_records(records.path(), 1).unwrap().0;
            records.calibration = options.calibration_signature();
            let save = |report| {
                cache
                    .keep(&records, report, job::matched_size_signature(&options))
                    .unwrap();
            };
            // A missing or provisional measurement still leaves reusable page records.
            let mut report = json!({"pageCount":1,"placementAnchorSummary":{"test":1}});
            save(report.clone());
            let without = cache.restore(&first, &basis, &options).unwrap();
            assert_eq!(without.pages.len(), 1);
            assert!(without.matched_size().is_none());
            report["matchedSizeReview"] = json!({
                "settled":false, "targetWidthPoints":400., "targetHeightPoints":600.,
                "croppedMarginScale":2.5
            });
            save(report.clone());
            let provisional = cache.restore(&first, &basis, &options).unwrap();
            assert!(provisional.matched_size().is_none());
            report["matchedSizeReview"]["settled"] = json!(true);
            save(report);
        }
        basis.generation += 1;
        let next = supervisor();
        // There is no executable engine. A miss cannot produce these records.
        let restored = job::detect(
            &next,
            1,
            basis.clone(),
            &gray,
            &jobs::Stop::default(),
            Some(source(&basis, 1)),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(restored.pages[0].layout, job::Layout::Spread);
        assert_eq!(
            restored.book_order,
            Some(crate::scan::settings::ReadingOrder::Rtl)
        );
        assert_eq!(fs::read(restored.path()).unwrap(), bytes);
        assert_eq!(restored.summary["test"], 1);
        assert!(restored.fits(&basis, &gray));
        assert!(restored.review(&gray)["matchedPageSize"].is_null());
        assert_eq!(
            restored.review(&options)["matchedPageSize"],
            json!({"widthPoints":400., "heightPoints":600., "croppedMarginScale":2.5})
        );
        // A verified copy gets a fresh file identity but keeps the content key.
        let private = profile.join("reopened-private.pdf");
        fs::copy(&basis.input, &private).unwrap();
        let pinned = basis.on_base(&private);
        let reopened = job::detect(
            &next,
            1,
            pinned.clone(),
            &gray,
            &jobs::Stop::default(),
            Some(source(&pinned, 1)),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(fs::read(reopened.path()).unwrap(), bytes);
        assert!(reopened.fits(&pinned, &gray));
        fs::write(&private, b"other").unwrap();
        let changed = source(&pinned, 1);
        assert!(
            Cache::open(&changed, &pinned, &next)
                .unwrap()
                .restore(&next, &pinned, &gray)
                .is_none()
        );
        let miss = |basis: &Basis, options: &Options, count| {
            let file = source(basis, count);
            let cache = Cache::open(&file, basis, &next).unwrap();
            assert!(cache.restore(&next, basis, options).is_none());
        };
        miss(
            &basis,
            &Options {
                crop: !options.crop,
                ..options.clone()
            },
            1,
        );
        miss(&basis, &options, 2);
        fs::write(&engine, b"two").unwrap();
        miss(&basis, &options, 1);
        fs::write(&engine, b"one").unwrap();
        fs::write(&basis.input, b"other").unwrap();
        basis.file_revision = Some(engine::file_revision(&basis.input).unwrap());
        miss(&basis, &options, 1);
        fs::write(&basis.input, b"first").unwrap();
        basis.file_revision = Some(engine::file_revision(&basis.input).unwrap());
        fs::remove_file(preferences::detections_path(profile)).unwrap();
        miss(&basis, &options, 1);
    }

    #[test]
    fn restart_reuses_detection_even_with_fifty_saved_document_choices() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        let engine = profile.join("detector");
        fs::write(&engine, b"one").unwrap();
        let supervisor = || {
            Supervisor::new(jobs::Config {
                engine: engine.clone(),
                root: profile.join("scratch"),
                max_running: 1,
                inactivity_timeout: jobs::DEFAULT_INACTIVITY_TIMEOUT,
            })
        };

        // Pre-fill all 50 documentOverrides slots with real choices for other documents.
        let overrides: serde_json::Map<String, Value> = (1..=50u32)
            .map(|i| {
                (
                    format!("{i:064x}"),
                    json!({"lastUsedAtMs": f64::from(i), "layoutMode": "force-single"}),
                )
            })
            .collect();
        let choices_before = serde_json::to_vec_pretty(&json!({
            "schemaVersion": 2,
            "settings": {},
            "documentOverrides": overrides,
        }))
        .unwrap();
        fs::write(preferences::path(profile), &choices_before).unwrap();

        let input = profile.join("input.pdf");
        fs::write(&input, b"fifty-plus-one").unwrap();
        let mut basis = Basis {
            file_revision: Some(engine::file_revision(&input).unwrap()),
            input,
            generation: 1,
            copy_of: None,
        };
        let source = |basis: &Basis| job::DetectionSource {
            profile: profile.to_owned(),
            count: 1,
            file: FileId::of(&basis.input).unwrap(),
            sha256: None,
        };
        let options = Options::default();
        let record = br#"{"pageNumber":1,"classification":"two-page-spread","confidence":0.9}"#;
        let mut bytes = 16_u64.to_le_bytes().to_vec();
        bytes.extend((16 + record.len() as u64).to_le_bytes());
        bytes.extend(record);
        {
            let first = supervisor();
            let file = source(&basis);
            let cache = Cache::open(&file, &basis, &first).unwrap();
            let mut records = Records::for_test(
                &profile.join("scratch"),
                basis.clone(),
                options.detection_signature(),
                Vec::new(),
            );
            fs::write(records.path(), &bytes).unwrap();
            records.pages = read_records(records.path(), 1).unwrap().0;
            records.calibration = options.calibration_signature();
            let report = json!({"pageCount": 1, "placementAnchorSummary": {"ok": true}});
            cache
                .keep(&records, report, job::matched_size_signature(&options))
                .expect("detection must store even when 50 document choices exist");
        }

        // Restart with a fresh supervisor and no executable engine: only the cache can supply records.
        basis.generation += 1;
        let next = supervisor();
        let restored = job::detect(
            &next,
            1,
            basis.clone(),
            &options,
            &jobs::Stop::default(),
            Some(source(&basis)),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(restored.pages[0].layout, job::Layout::Spread);
        assert_eq!(fs::read(restored.path()).unwrap(), bytes);

        // Every one of the 50 saved choices must remain byte-for-byte untouched.
        assert_eq!(
            fs::read(preferences::path(profile)).unwrap(),
            choices_before
        );
        let saved = preferences::load(profile, preferences::now_ms()).unwrap();
        for i in 1..=50u32 {
            assert_eq!(
                saved
                    .document_options(&format!("{i:064x}"))
                    .unwrap()
                    .layout_mode,
                crate::scan::settings::LayoutMode::ForceSingle
            );
        }
    }
}
