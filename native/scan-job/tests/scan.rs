use evb_native_support::job::Host;
use evb_scan_job::*;
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::PathBuf,
};
struct Files {
    dir: PathBuf,
    src: PathBuf,
}
impl Files {
    fn input_file(&self, i: usize) -> PathBuf {
        if i == 0 {
            self.src.clone()
        } else {
            self.dir.join("records")
        }
    }
}
impl Host for Files {
    fn input_len(&self, i: usize) -> io::Result<u64> {
        Ok(fs::metadata(self.input_file(i))?.len())
    }
    fn read_at(&self, i: usize, o: u64, b: &mut [u8]) -> io::Result<()> {
        let mut f = File::open(self.input_file(i))?;
        f.seek(SeekFrom::Start(o))?;
        f.read_exact(b)
    }
    fn create(&self, n: &str) -> io::Result<Box<dyn Write + '_>> {
        Ok(Box::new(File::create(self.dir.join(n))?))
    }
    fn scratch(&self, n: &str) -> io::Result<Option<Vec<u8>>> {
        self.dir
            .join(n)
            .exists()
            .then(|| fs::read(self.dir.join(n)))
            .transpose()
    }
    fn rename(&self, a: &str, b: &str) -> io::Result<()> {
        fs::rename(self.dir.join(a), self.dir.join(b))
    }
    fn remove(&self, n: &str) -> io::Result<()> {
        fs::remove_file(self.dir.join(n))
    }
    fn progress(&self, c: u32, t: u32) -> io::Result<()> {
        eprintln!("{c}/{t}");
        Ok(())
    }
    fn workers(&self) -> usize {
        2
    }
}

#[test]
fn scan_and_resume() -> Result<(), Box<dyn std::error::Error>> {
    let host = Files {
        dir: std::env::temp_dir().join(format!("scan-{}", std::process::id())),
        src: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/electron/test-scanned.pdf"),
    };
    fs::create_dir(&host.dir)?;
    let settings = serde_json::json!({"layoutMode":"auto","outputMode":"auto","crop":true,"matchPageSize":true,"pageAlignment":"ink","marginsMm":{"leftMm":5,"topMm":5,"rightMm":5,"bottomMm":5},"pageOverrides":{}});
    let detection = DetectOptions {
        settings: settings.clone(),
    };
    let report = detect(&host, &detection)?;
    assert_eq!(report.page_count, 1);
    host.rename("output", "records")?;
    detect(&host, &detection)?;
    assert_eq!(host.scratch("output")?, host.scratch("records")?);
    let record = host.input(1)?;
    let offset = u64::from_le_bytes(record[..8].try_into()?) as usize;
    let verdict: serde_json::Value = serde_json::from_slice(&record[offset..])?;
    assert_eq!(verdict["classification"], "single-uncut-page");
    assert_eq!(verdict["recommendedOutputMode"], "bw");
    let options = ConvertOptions {
        settings,
        detection: Some(true),
        ..Default::default()
    };
    let report = convert(&host, &options)?;
    assert_eq!(report.summary.unwrap().output_pages, 1);
    assert_eq!(report.output_mappings[0]["half"], "full");
    let pdf = host.scratch("output")?.unwrap();
    assert_eq!(evb_pdf_page_ops::ScanSource::open(&pdf)?.page_count(), 1);
    let report = convert(&host, &options)?;
    assert_eq!(report.summary.unwrap().input_pages, 1);
    // Each publication gets a fresh trailer ID. All page objects, streams,
    // offsets and the remaining trailer must be identical on resume.
    fn omit_id(mut bytes: Vec<u8>) -> Vec<u8> {
        while let Some(start) = bytes.windows(5).rposition(|b| b == b"/ID[<") {
            let end = bytes[start..].iter().position(|b| *b == b']').unwrap() + start;
            bytes.drain(start..=end);
        }
        bytes
    }
    assert_eq!(omit_id(host.scratch("output")?.unwrap()), omit_id(pdf));
    fs::remove_dir_all(host.dir)?;
    Ok(())
}

#[test]
fn zoom_replays_one_viewport_on_the_source_grid() -> Result<(), Box<dyn std::error::Error>> {
    let host = Files {
        dir: std::env::temp_dir().join(format!("scan-tile-{}", std::process::id())),
        src: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/electron/test-scanned.pdf"),
    };
    fs::create_dir(&host.dir)?;
    let options = ConvertOptions {
        settings: serde_json::json!({"layoutMode":"force-single","outputMode":"grayscale","matchPageSize":false,"crop":false,"pageOverrides":{}}),
        preview: Some(1),
        preview_dpi: Some(36),
        review: Some(
            serde_json::json!({"detail":{"outputMode":"grayscale","viewports":{"full":{"rotationDegrees":0,"xNormalized":0.25,"yNormalized":0.25,"widthNormalized":0.5,"heightNormalized":0.5}}}}),
        ),
        ..Default::default()
    };
    let result = convert(&host, &options)?.preview.unwrap();
    let leaf = &result["outputs"][0];
    let region = &leaf["metadata"]["renderRegion"];
    assert_eq!(leaf["metadata"]["renderDpi"].as_f64(), Some(72.));
    let bytes = host.scratch("output")?.unwrap();
    let offset = result["rawLength"].as_u64().unwrap() as usize;
    let tile = &bytes[offset..];
    assert_eq!(tile.len(), leaf["length"].as_u64().unwrap() as usize);
    assert_eq!(&tile[..8], b"\x89PNG\r\n\x1a\n");
    for (k, start) in [("widthPx", 16), ("heightPx", 20)] {
        let n = u32::from_be_bytes(tile[start..start + 4].try_into()?);
        assert_eq!(region[k].as_f64(), Some(f64::from(n)));
        assert!(
            n > 0
                && f64::from(n)
                    < leaf["metadata"][if k == "widthPx" {
                        "outputWidthPx"
                    } else {
                        "outputHeightPx"
                    }]
                    .as_f64()
                    .unwrap()
        );
    }
    fs::remove_dir_all(host.dir)?;
    Ok(())
}

/// Base CLI d2e9dc541d with no option flags, using its desktop worker bundles.
#[test]
fn desktop_cli_summaries() -> Result<(), Box<dyn std::error::Error>> {
    let golden: serde_json::Value =
        serde_json::from_str(include_str!("../../protocol-fixtures/scan-cli.json"))?;
    for (i, case) in golden["cases"].as_array().unwrap().iter().enumerate() {
        let host = Files {
            dir: std::env::temp_dir().join(format!("scan-cli-{}-{i}", std::process::id())),
            src: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures")
                .join(case["fixture"].as_str().unwrap()),
        };
        fs::create_dir(&host.dir)?;
        let settings = golden["settings"].clone();
        detect(
            &host,
            &DetectOptions {
                settings: settings.clone(),
            },
        )?;
        host.rename("output", "records")?;
        let report = convert(
            &host,
            &ConvertOptions {
                settings,
                detection: Some(true),
                diagnostics: Some(true),
                ..Default::default()
            },
        )?;
        assert_eq!(serde_json::to_value(report.summary)?, case["summary"]);
        assert_eq!(
            serde_json::to_value(report.output_mappings)?,
            case["mappings"]
        );
        let modes: Vec<_> = report
            .per_page_stream_sizes
            .iter()
            .map(|row| &row["semanticMode"])
            .collect();
        assert_eq!(serde_json::to_value(modes)?, case["modes"]);
        fs::remove_dir_all(host.dir)?;
    }
    Ok(())
}
