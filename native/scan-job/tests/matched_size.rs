use evb_native_support::job::Host;
use evb_scan_job::*;
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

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
    fn progress(&self, _c: u32, _t: u32) -> io::Result<()> {
        Ok(())
    }
    fn workers(&self) -> usize {
        2
    }
}

struct RunOutcome {
    saved_width_pt: f64,
    saved_height_pt: f64,
    review: Value,
}

fn build_pdf(ordinary_count: u32, wide_count: u32) -> Vec<u8> {
    let total = ordinary_count + wide_count;
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize; (3 + total) as usize];
    let push_obj = |out: &mut Vec<u8>, offsets: &mut [usize], id: u32, body: &str| {
        offsets[id as usize] = out.len();
        let _ = write!(out, "{id} 0 obj\n{body}\nendobj\n");
    };
    let kids: Vec<String> = (0..total).map(|i| format!("{} 0 R", 3 + i)).collect();
    push_obj(
        &mut out,
        &mut offsets,
        1,
        "<< /Type /Catalog /Pages 2 0 R >>",
    );
    push_obj(
        &mut out,
        &mut offsets,
        2,
        &format!(
            "<< /Type /Pages /Count {total} /Kids [{}] >>",
            kids.join(" ")
        ),
    );
    let content_id = 3 + total;
    offsets.push(0);
    let content_wide_id = 4 + total;
    offsets.push(0);
    for i in 0..total {
        let wide = i >= ordinary_count;
        let w = if wide { 33 } else { 24 };
        let stream_id = if wide { content_wide_id } else { content_id };
        push_obj(
            &mut out,
            &mut offsets,
            3 + i,
            &format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} 36] /Resources << >> /Contents {stream_id} 0 R >>"
            ),
        );
    }
    let ord_stream = "0.11 0.17 0.27 rg 4 6 16 24 re f\n";
    push_obj(
        &mut out,
        &mut offsets,
        content_id,
        &format!(
            "<< /Length {} >>\nstream\n{ord_stream}endstream",
            ord_stream.len()
        ),
    );
    let wide_stream = "0.11 0.17 0.27 rg 6 6 21 24 re f\n";
    push_obj(
        &mut out,
        &mut offsets,
        content_wide_id,
        &format!(
            "<< /Length {} >>\nstream\n{wide_stream}endstream",
            wide_stream.len()
        ),
    );
    let xref_pos = out.len();
    let count = offsets.len();
    let _ = writeln!(out, "xref\n0 {count}");
    let _ = writeln!(out, "0000000000 65535 f ");
    for &off in &offsets[1..] {
        let _ = writeln!(out, "{off:010} 00000 n ");
    }
    let _ = write!(
        out,
        "trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n"
    );
    out
}

fn run_case(
    pdf_bytes: &[u8],
    total_pages: u32,
    narrow_page: u32,
) -> std::result::Result<RunOutcome, Box<dyn std::error::Error>> {
    let tmp = TempDir::new("scan-matched-size")?;
    let src = tmp.0.join("input.pdf");
    fs::write(&src, pdf_bytes)?;
    let host = Files {
        dir: tmp.0.clone(),
        src,
    };

    let mut page_overrides = serde_json::Map::new();
    for n in 1..=total_pages {
        let width_normalized = if n == narrow_page { 0.76 } else { 0.9 };
        page_overrides.insert(
            n.to_string(),
            json!({
                "rotationDegrees": 0,
                "skewDegrees": 0,
                "manualContentBoxes": {
                    "full": {
                        "xNormalized": 0.05,
                        "yNormalized": 0.1,
                        "widthNormalized": width_normalized,
                        "heightNormalized": 0.8,
                        "rotationDegrees": 0
                    }
                }
            }),
        );
    }

    let settings = json!({
        "layoutMode": "force-single",
        "outputMode": "color",
        "crop": true,
        "matchPageSize": true,
        "illuminationNormalization": false,
        "marginsMm": { "leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0 },
        "pageOverrides": page_overrides
    });

    let det_report = detect(
        &host,
        &DetectOptions {
            settings: settings.clone(),
        },
    )?;
    host.rename("output", "records")?;
    let review = det_report
        .matched_size_review
        .ok_or("missing matchedSizeReview from detect")?;

    let conv_report = convert(
        &host,
        &ConvertOptions {
            settings,
            detection: Some(true),
            pages: Some(vec![1]),
            ..Default::default()
        },
    )?;
    assert_eq!(
        conv_report.summary.ok_or("missing summary")?.output_pages,
        1
    );

    let out_pdf = host.scratch("output")?.ok_or("missing output PDF")?;
    let mut out_src = evb_pdf_page_ops::ScanSource::open(&out_pdf)?;
    assert_eq!(out_src.page_count(), 1);
    let info: Value = serde_json::from_slice(&out_src.inspect(1, 1)?)?;
    let page = &info["pages"][0];
    let saved_width_pt = page["widthPoints"].as_f64().ok_or("missing widthPoints")?;
    let saved_height_pt = page["heightPoints"]
        .as_f64()
        .ok_or("missing heightPoints")?;

    Ok(RunOutcome {
        saved_width_pt,
        saved_height_pt,
        review,
    })
}

fn assert_dims(label: &str, outcome: &RunOutcome, expected_w: f64, expected_h: f64) {
    assert!(
        (outcome.saved_width_pt - expected_w).abs() < 0.05
            && (outcome.saved_height_pt - expected_h).abs() < 0.05,
        "{label}: expected saved page 1 {expected_w:.2}x{expected_h:.2} pt, got {:.2}x{:.2} pt (review totalCount={}, entries={})",
        outcome.saved_width_pt,
        outcome.saved_height_pt,
        outcome.review["totalCount"],
        outcome.review["entries"].as_array().map_or(0, Vec::len),
    );
}

#[test]
fn matched_page_size_is_independent_of_narrow_minority_crop_position(
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    // Small-document control: 12 ordinary (24x36 pt) + 3 wider (33x36 pt).
    let small_pdf = build_pdf(12, 3);
    let small_a = run_case(&small_pdf, 15, 13)?;
    let small_b = run_case(&small_pdf, 15, 15)?;
    eprintln!(
        "control A (13): {:.2}x{:.2} pt, totalCount={}, entries={}",
        small_a.saved_width_pt,
        small_a.saved_height_pt,
        small_a.review["totalCount"],
        small_a.review["entries"].as_array().map_or(0, Vec::len),
    );
    eprintln!(
        "control B (15): {:.2}x{:.2} pt, totalCount={}, entries={}",
        small_b.saved_width_pt,
        small_b.saved_height_pt,
        small_b.review["totalCount"],
        small_b.review["entries"].as_array().map_or(0, Vec::len),
    );
    assert_dims("control A", &small_a, 25.08, 28.80);
    assert_dims("control B", &small_b, 25.08, 28.80);
    assert_eq!(small_a.review["totalCount"], 2);
    assert_eq!(small_b.review["totalCount"], 2);
    assert_eq!(small_a.review["entries"].as_array().unwrap().len(), 2);
    assert_eq!(small_b.review["entries"].as_array().unwrap().len(), 2);

    // F07.1: 400 ordinary (24x36 pt) + 130 wider (33x36 pt) = 530 pages.
    // All wider sheets crop to 29.70x28.80 (>= 1.2 * 21.60 = 25.92) except one at 25.08x28.80.
    let large_pdf = build_pdf(400, 130);
    let large_a = run_case(&large_pdf, 530, 401)?;
    let large_b = run_case(&large_pdf, 530, 530)?;
    eprintln!(
        "F07.1 A (401): {:.2}x{:.2} pt, totalCount={}, entries={}",
        large_a.saved_width_pt,
        large_a.saved_height_pt,
        large_a.review["totalCount"],
        large_a.review["entries"].as_array().map_or(0, Vec::len),
    );
    eprintln!(
        "F07.1 B (530): {:.2}x{:.2} pt, totalCount={}, entries={}",
        large_b.saved_width_pt,
        large_b.saved_height_pt,
        large_b.review["totalCount"],
        large_b.review["entries"].as_array().map_or(0, Vec::len),
    );

    assert_dims("F07.1 A (narrow on 401)", &large_a, 25.08, 28.80);
    assert_dims("F07.1 B (narrow on 530)", &large_b, 25.08, 28.80);
    assert!((large_a.saved_width_pt - large_b.saved_width_pt).abs() < 0.01);
    assert!((large_a.saved_height_pt - large_b.saved_height_pt).abs() < 0.01);
    assert_eq!(large_a.review["totalCount"], 129);
    assert_eq!(large_b.review["totalCount"], 129);
    let entries_a = large_a.review["entries"].as_array().unwrap();
    let entries_b = large_b.review["entries"].as_array().unwrap();
    assert_eq!(entries_a.len(), 64);
    assert_eq!(entries_b.len(), 64);
    assert_eq!(entries_a[0]["pageNumber"], 402);
    assert_eq!(entries_a[63]["pageNumber"], 465);
    assert_eq!(entries_b[0]["pageNumber"], 401);
    assert_eq!(entries_b[63]["pageNumber"], 464);
    for entry in entries_a.iter().chain(entries_b.iter()) {
        assert_eq!(entry["role"], "fitted-to-canvas");
        assert_eq!(entry["axes"], "width");
    }

    Ok(())
}
