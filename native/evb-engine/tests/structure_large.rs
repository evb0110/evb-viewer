use evb_engine::{run, Control};
use evb_native_support::{job::Host, NativeError, NativeErrorCode};
use evb_pdf_page_ops::{
    optimization::{optimize, OptimizeOptions, OptimizePreset},
    structure::{execute_sources, Operation},
};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const SINGLE_STREAM_OVER_2GIB_BYTES: u64 = 2_254_857_830; // ~2.1 GiB (> 2^31 - 1)

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "evb-structure-large-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct SparsePdfLayout {
    total_len: u64,
    xref_start: u64,
    hole_start: u64,
    hole_end: u64,
}

fn write_at(file: &mut File, pos: &mut u64, bytes: &[u8]) {
    file.seek(SeekFrom::Start(*pos)).unwrap();
    file.write_all(bytes).unwrap();
    *pos += bytes.len() as u64;
}

fn write_sparse_single_stream_pdf(
    path: &Path,
    payload_bytes: u64,
    corrupt_xref: bool,
) -> SparsePdfLayout {
    let mut file = File::create(path).unwrap();
    let mut pos: u64 = 0;
    let mut offsets = [0u64; 5];

    write_at(&mut file, &mut pos, b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");

    offsets[1] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
    );

    offsets[2] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
    );

    offsets[3] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Contents 4 0 R >>\nendobj\n",
    );

    offsets[4] = pos;
    let stream_header = format!("4 0 obj\n<< /Length {payload_bytes} >>\nstream\n");
    write_at(&mut file, &mut pos, stream_header.as_bytes());
    let hole_start = pos;
    pos += payload_bytes - 1;
    let hole_end = pos;
    write_at(&mut file, &mut pos, &[0x20]);
    write_at(&mut file, &mut pos, b"\nendstream\nendobj\n");

    let xref_start = if corrupt_xref { 1 } else { pos };
    let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len());
    for &offset in &offsets[1..] {
        xref.push_str(&format!("{offset:010} 00000 n \n"));
    }
    xref.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_start}\n%%EOF\n",
        offsets.len()
    ));
    write_at(&mut file, &mut pos, xref.as_bytes());
    file.flush().unwrap();

    SparsePdfLayout {
        total_len: pos,
        xref_start,
        hole_start,
        hole_end,
    }
}

/// Appends a minimal incremental revision (FreeText annotation + updated page 3 + `/Prev` xref)
/// onto an existing sparse PDF without touching the 2.1 GiB stream hole.
fn append_incremental_annotation(path: &Path, prev_xref: u64) -> u64 {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    let mut pos = file.seek(SeekFrom::End(0)).unwrap();

    write_at(&mut file, &mut pos, b"\n");
    let obj3_offset = pos;
    write_at(
        &mut file,
        &mut pos,
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Contents 4 0 R /Annots [5 0 R] >>\nendobj\n",
    );
    let obj5_offset = pos;
    write_at(
        &mut file,
        &mut pos,
        b"5 0 obj\n<< /Type /Annot /Subtype /FreeText /Rect [100 600 300 660] /Contents (Saved annotation on 2.1 GiB single-stream PDF) /P 3 0 R >>\nendobj\n",
    );
    let xref_offset = pos;
    let tail = format!(
        "xref\n3 1\n{obj3_offset:010} 00000 n \n5 1\n{obj5_offset:010} 00000 n \ntrailer\n<< /Size 6 /Root 1 0 R /Prev {prev_xref} >>\nstartxref\n{xref_offset}\n%%EOF\n"
    );
    write_at(&mut file, &mut pos, tail.as_bytes());
    file.flush().unwrap();
    pos
}

fn run_job(inputs: &[&Path], scratch: &Path, job: Value) -> Value {
    let request = json!({
        "inputs": inputs,
        "scratch": scratch,
        "job": job,
    });
    serde_json::to_value(run(
        &serde_json::to_vec(&request).unwrap(),
        &Control::default(),
        &|_, _| {},
    ))
    .unwrap()
}

fn minimal_pdf(pages_dict: &str, extra_objects: &[(u32, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets: Vec<(u32, usize)> = Vec::new();

    offsets.push((1, out.len()));
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    offsets.push((2, out.len()));
    out.extend_from_slice(format!("2 0 obj\n{pages_dict}\nendobj\n").as_bytes());

    for &(id, body) in extra_objects {
        offsets.push((id, out.len()));
        out.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
    }

    let max_id = offsets.iter().map(|(id, _)| *id).max().unwrap_or(0);
    let xref_start = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", max_id + 1).as_bytes());
    for num in 1..=max_id {
        if let Some((_, off)) = offsets.iter().find(|(id, _)| *id == num) {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        } else {
            out.extend_from_slice(b"0000000000 65535 f \n");
        }
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_start}\n%%EOF\n",
            max_id + 1
        )
        .as_bytes(),
    );
    out
}

/// Virtual 2.1 GiB host backed by a real sparse file that panics if any read touches the hole
/// or if any output file is created when none should be.
struct GuardedSparseHost {
    path: PathBuf,
    total_len: u64,
    forbidden_hole_start: u64,
    forbidden_hole_end: u64,
    bytes_read: AtomicU64,
    forbid_all_reads: bool,
}

impl Host for GuardedSparseHost {
    fn input_len(&self, index: usize) -> io::Result<u64> {
        assert_eq!(index, 0);
        Ok(self.total_len)
    }

    fn read_at(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        assert_eq!(index, 0);
        assert!(
            !self.forbid_all_reads,
            "unexpected read_at({offset}, {}) during preflight-rejected operation",
            buffer.len()
        );
        let end = offset.checked_add(buffer.len() as u64).unwrap();
        assert!(
            end <= self.forbidden_hole_start || offset >= self.forbidden_hole_end,
            "read [{offset}, {end}) overlapped sparse hole [{}, {})",
            self.forbidden_hole_start,
            self.forbidden_hole_end
        );
        self.bytes_read
            .fetch_add(buffer.len() as u64, Ordering::Relaxed);
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(offset))?;
        io::Read::read_exact(&mut file, buffer)
    }

    fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
        panic!("unexpected scratch create({name:?})");
    }

    fn scratch(&self, _name: &str) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn rename(&self, _from: &str, _to: &str) -> io::Result<()> {
        Ok(())
    }

    fn remove(&self, _name: &str) -> io::Result<()> {
        Ok(())
    }

    fn progress(&self, _completed: u32, _total: u32) -> io::Result<()> {
        Ok(())
    }

    fn workers(&self) -> usize {
        1
    }
}

#[test]
fn sparse_over_2gib_single_stream_structure_and_too_large_gates() {
    let dir = TempDir::new("2gib");
    let pdf_path = dir.path().join("single-stream-2.1gib.pdf");
    let layout = write_sparse_single_stream_pdf(&pdf_path, SINGLE_STREAM_OVER_2GIB_BYTES, false);
    assert!(layout.total_len > 2_147_483_647);

    // 1. Prove hole is never read or allocated for page-count, check, and inspect.
    let guarded = GuardedSparseHost {
        path: pdf_path.clone(),
        total_len: layout.total_len,
        // Allow bounded header/tail windows (TAIL_BYTES = 64 KiB); forbid reading the >2.09 GiB interior hole.
        forbidden_hole_start: layout.hole_start + 128 * 1024,
        forbidden_hole_end: layout.hole_end - 128 * 1024,
        bytes_read: AtomicU64::new(0),
        forbid_all_reads: false,
    };
    let source = (evb_pdf_page_ops::job_source(&guarded, 0), layout.total_len);
    let pc = execute_sources(&Operation::PageCount, &[source], &mut io::sink()).unwrap();
    assert_eq!(pc.page_count, 1);
    assert!(pc.warnings.is_empty());

    let source = (evb_pdf_page_ops::job_source(&guarded, 0), layout.total_len);
    let chk = execute_sources(&Operation::Check, &[source], &mut io::sink()).unwrap();
    assert_eq!(chk.page_count, 1);
    assert!(chk.warnings.is_empty());

    let source = (evb_pdf_page_ops::job_source(&guarded, 0), layout.total_len);
    let insp = execute_sources(
        &Operation::Inspect {
            objects: vec!["1 0 R".into()],
        },
        &[source],
        &mut io::sink(),
    )
    .unwrap();
    assert_eq!(insp.page_count, 1);
    assert!(insp.warnings.is_empty());
    assert!(
        guarded.bytes_read.load(Ordering::Relaxed) < 1024 * 1024,
        "expected tiny positional reads across page-count+check+inspect, got {} bytes",
        guarded.bytes_read.load(Ordering::Relaxed)
    );

    // 2. Prove remaining eager structure ops reject oversize BEFORE reading any bytes,
    //    and file-backed streaming ops (including desktop optimize) reject oversize single
    //    streams without touching the sparse hole or creating scratch files.
    let zero_read_host = GuardedSparseHost {
        path: pdf_path.clone(),
        total_len: layout.total_len,
        forbidden_hole_start: 0,
        forbidden_hole_end: layout.total_len,
        bytes_read: AtomicU64::new(0),
        forbid_all_reads: true,
    };
    {
        let op = Operation::ConformanceRepair;
        let source = (
            evb_pdf_page_ops::job_source(&zero_read_host, 0),
            layout.total_len,
        );
        let err = execute_sources(&op, &[source], &mut io::sink()).unwrap_err();
        let native = err
            .downcast_ref::<NativeError>()
            .unwrap_or_else(|| panic!("{op:?}: expected NativeError, got {err}"));
        assert_eq!(native.code, NativeErrorCode::TooLarge, "{op:?}");
    }
    for op in [
        Operation::Rewrite,
        Operation::Rotate {
            rotations: vec![evb_pdf_page_ops::structure::Rotation {
                degrees: 90,
                range: "1".into(),
            }],
        },
        Operation::LosslessRewrite,
        Operation::OptimizeRewrite { recompress: true },
    ] {
        let source = (evb_pdf_page_ops::job_source(&guarded, 0), layout.total_len);
        let err = execute_sources(&op, &[source], &mut io::sink()).unwrap_err();
        let native = err
            .downcast_ref::<NativeError>()
            .unwrap_or_else(|| panic!("{op:?}: expected NativeError, got {err}"));
        assert_eq!(native.code, NativeErrorCode::TooLarge, "{op:?}");
    }
    let opt_options = OptimizeOptions {
        preset: OptimizePreset::BalancedScanned,
        settings: None,
        remove_pdfa: None,
        comparison_bytes: None,
    };
    let opt_err = optimize(&guarded, &opt_options).unwrap_err();
    let opt_native = opt_err
        .downcast_ref::<NativeError>()
        .expect("optimize must return NativeError::TooLarge");
    assert_eq!(opt_native.code, NativeErrorCode::TooLarge);

    // 3. Full job-level protocol checks via evb_engine::run.
    let scratch = dir.path().join("scratch");
    for (label, job) in [
        (
            "page-count",
            json!({ "kind": "pdf-structure", "options": { "kind": "page-count" } }),
        ),
        (
            "check",
            json!({ "kind": "pdf-structure", "options": { "kind": "check" } }),
        ),
        (
            "inspect-1-0-R",
            json!({ "kind": "pdf-structure", "options": { "kind": "inspect", "objects": ["1 0 R"] } }),
        ),
        (
            "inspect-padded-and-stream",
            json!({ "kind": "pdf-structure", "options": { "kind": "inspect", "objects": ["0001 00 R", "4 0 R"] } }),
        ),
    ] {
        let ev = run_job(&[&pdf_path], &scratch, job);
        assert_eq!(ev["type"], "result", "{label}: {ev}");
        assert_eq!(ev["result"]["report"]["pageCount"], 1, "{label}: {ev}");
        assert_eq!(
            ev["result"]["report"]["warnings"],
            json!([]),
            "{label}: {ev}"
        );
        assert!(ev["result"]["output"].is_null(), "{label}: {ev}");
    }

    // Generation mismatch, missing ref, and malformed ref must all refuse.
    for bad_ref in ["1 1 R", "4 2 R", "999 0 R", "1 +0 R", "not-a-ref"] {
        let ev = run_job(
            &[&pdf_path],
            &scratch,
            json!({ "kind": "pdf-structure", "options": { "kind": "inspect", "objects": [bad_ref] } }),
        );
        assert_eq!(ev["type"], "error", "inspect {bad_ref}: {ev}");
    }

    // 4. Incremental annotation append (mirrors desktopQpdfWasm.test.ts save flow).
    let appended_len = append_incremental_annotation(&pdf_path, layout.xref_start);
    assert!(appended_len > layout.total_len);
    for job in [
        json!({ "kind": "pdf-structure", "options": { "kind": "page-count" } }),
        json!({ "kind": "pdf-structure", "options": { "kind": "check" } }),
        json!({ "kind": "pdf-structure", "options": { "kind": "inspect", "objects": ["1 0 R", "3 0 R", "5 0 R"] } }),
    ] {
        let ev = run_job(&[&pdf_path], &scratch, job);
        assert_eq!(ev["type"], "result", "post-append: {ev}");
        assert_eq!(ev["result"]["report"]["pageCount"], 1);
        assert_eq!(ev["result"]["report"]["warnings"], json!([]));
    }
    let bad_appended_gen = run_job(
        &[&pdf_path],
        &scratch,
        json!({ "kind": "pdf-structure", "options": { "kind": "inspect", "objects": ["5 1 R"] } }),
    );
    assert_eq!(bad_appended_gen["type"], "error");

    // 5. Oversize rewrite/repair/lossless/optimize-rewrite/rotate/assemble-pages raise typed 'too-large'
    //    and leave no output file in scratch.
    let small_path = dir.path().join("small.pdf");
    fs::write(
        &small_path,
        minimal_pdf(
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            &[(
                3,
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> >>",
            )],
        ),
    )
    .unwrap();

    for (label, inputs, job) in [
        (
            "rewrite",
            vec![pdf_path.as_path()],
            json!({ "kind": "pdf-structure", "options": { "kind": "rewrite" } }),
        ),
        (
            "conformance-repair",
            vec![pdf_path.as_path()],
            json!({ "kind": "pdf-structure", "options": { "kind": "conformance-repair" } }),
        ),
        (
            "lossless-rewrite",
            vec![pdf_path.as_path()],
            json!({ "kind": "pdf-structure", "options": { "kind": "lossless-rewrite" } }),
        ),
        (
            "optimize-rewrite",
            vec![pdf_path.as_path()],
            json!({ "kind": "pdf-structure", "options": { "kind": "optimize-rewrite", "recompress": true } }),
        ),
        (
            "rotate",
            vec![pdf_path.as_path()],
            json!({ "kind": "pdf-structure", "options": { "kind": "rotate", "rotations": [{ "degrees": 90, "range": "1" }] } }),
        ),
        (
            "assemble-pages",
            vec![small_path.as_path(), pdf_path.as_path()],
            json!({
                "kind": "pdf-structure",
                "options": {
                    "kind": "assemble-pages",
                    "primary": 0,
                    "selections": [{ "input": 0, "range": "1" }, { "input": 1, "range": "1" }],
                    "coalesce": false
                }
            }),
        ),
    ] {
        let s = dir.path().join(format!("scratch-{label}"));
        let ev = run_job(&inputs, &s, job);
        assert_eq!(ev["type"], "error", "{label}: {ev}");
        assert_eq!(ev["code"], "too-large", "{label}: {ev}");
        assert!(
            !s.join("result/output").exists(),
            "{label}: must not leave scratch output file on too-large"
        );
    }

    // 5b. Job-level optimize on an oversize (> 512 MiB) sparse PDF also raises typed 'too-large'.
    let oversize_opt_path = dir.path().join("oversize-optimize.pdf");
    write_sparse_single_stream_pdf(&oversize_opt_path, 513 * 1024 * 1024, false);
    let opt_scratch = dir.path().join("scratch-optimize");
    let opt_ev = run_job(
        &[&oversize_opt_path],
        &opt_scratch,
        json!({ "kind": "optimize", "options": { "preset": "balancedScanned" } }),
    );
    assert_eq!(opt_ev["type"], "error", "optimize oversize: {opt_ev}");
    assert_eq!(opt_ev["code"], "too-large", "optimize oversize: {opt_ev}");

    // 6. Corrupt-xref 2.1 GiB PDF fails check/page-count cleanly and raises too-large on conformance-repair.
    let corrupt_path = dir.path().join("corrupt-2.1gib.pdf");
    write_sparse_single_stream_pdf(&corrupt_path, SINGLE_STREAM_OVER_2GIB_BYTES, true);
    let corrupt_check = run_job(
        &[&corrupt_path],
        &scratch,
        json!({ "kind": "pdf-structure", "options": { "kind": "check" } }),
    );
    assert_eq!(corrupt_check["type"], "error", "{corrupt_check}");
    let corrupt_repair = run_job(
        &[&corrupt_path],
        &scratch,
        json!({ "kind": "pdf-structure", "options": { "kind": "conformance-repair" } }),
    );
    assert_eq!(corrupt_repair["type"], "error", "{corrupt_repair}");
    assert_eq!(corrupt_repair["code"], "too-large", "{corrupt_repair}");
}

#[test]
fn zero_pages_refused_damaged_xref_recovered_and_eager_stream_checked() {
    let dir = TempDir::new("semantics");
    let scratch = dir.path().join("scratch");

    // 1. Zero-page PDF is refused on page-count, check, and inspect.
    let zero_path = dir.path().join("zero-pages.pdf");
    fs::write(
        &zero_path,
        minimal_pdf("<< /Type /Pages /Kids [] /Count 0 >>", &[]),
    )
    .unwrap();

    let pc = run_job(
        &[&zero_path],
        &scratch,
        json!({ "kind": "pdf-structure", "options": { "kind": "page-count" } }),
    );
    assert_eq!(pc["type"], "error", "zero-page page-count: {pc}");
    assert_eq!(pc["code"], "no-pages", "zero-page page-count: {pc}");

    let chk = run_job(
        &[&zero_path],
        &scratch,
        json!({ "kind": "pdf-structure", "options": { "kind": "check" } }),
    );
    assert_eq!(chk["type"], "error", "zero-page check: {chk}");

    // 2. Damaged-xref PDF within eager limits recovers on page-count, check, and rewrite.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/electron/scans/reckendorf-1895-scan-1-page.pdf");
    let mut damaged = fs::read(&fixture).unwrap();
    let pos = damaged.windows(9).rposition(|w| w == b"startxref").unwrap();
    damaged.truncate(pos);
    damaged.extend_from_slice(b"startxref\n9\n%%EOF\n");
    let damaged_path = dir.path().join("damaged-xref.pdf");
    fs::write(&damaged_path, &damaged).unwrap();

    for kind in ["page-count", "check"] {
        let ev = run_job(
            &[&damaged_path],
            &scratch,
            json!({ "kind": "pdf-structure", "options": { "kind": kind } }),
        );
        assert_eq!(ev["type"], "result", "damaged {kind}: {ev}");
        assert_eq!(ev["result"]["report"]["pageCount"], 1);
        assert!(
            !ev["result"]["report"]["warnings"]
                .as_array()
                .unwrap()
                .is_empty(),
            "damaged {kind} must report recovery warning: {ev}"
        );
    }

    let rewrite = run_job(
        &[&damaged_path],
        &scratch,
        json!({ "kind": "pdf-structure", "options": { "kind": "rewrite" } }),
    );
    assert_eq!(rewrite["type"], "result", "damaged rewrite: {rewrite}");
    let repaired_path = scratch.join(rewrite["result"]["output"].as_str().unwrap());
    let clean_check = run_job(
        &[&repaired_path],
        &dir.path().join("scratch-repaired"),
        json!({ "kind": "pdf-structure", "options": { "kind": "check" } }),
    );
    assert_eq!(clean_check["type"], "result", "{clean_check}");
    assert_eq!(clean_check["result"]["report"]["pageCount"], 1);
    assert_eq!(clean_check["result"]["report"]["warnings"], json!([]));

    // 3. Corrupt Flate stream within eager limits is still caught by check and inspect.
    let corrupt_flate = minimal_pdf(
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        &[
            (
                3,
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> /Contents 4 0 R >>",
            ),
            (
                4,
                "<< /Length 12 /Filter /FlateDecode >>\nstream\nnot-zlib-123\nendstream",
            ),
        ],
    );
    let flate_path = dir.path().join("corrupt-flate.pdf");
    fs::write(&flate_path, &corrupt_flate).unwrap();

    let flate_check = run_job(
        &[&flate_path],
        &scratch,
        json!({ "kind": "pdf-structure", "options": { "kind": "check" } }),
    );
    assert_eq!(
        flate_check["type"], "error",
        "corrupt flate check: {flate_check}"
    );

    let flate_inspect = run_job(
        &[&flate_path],
        &scratch,
        json!({ "kind": "pdf-structure", "options": { "kind": "inspect", "objects": ["1 0 R"] } }),
    );
    assert_eq!(
        flate_inspect["type"], "error",
        "corrupt flate inspect: {flate_inspect}"
    );

    // Page-count matches qpdf --show-npages: does not inflate content streams.
    let flate_count = run_job(
        &[&flate_path],
        &scratch,
        json!({ "kind": "pdf-structure", "options": { "kind": "page-count" } }),
    );
    assert_eq!(
        flate_count["type"], "result",
        "corrupt flate page-count: {flate_count}"
    );
    assert_eq!(flate_count["result"]["report"]["pageCount"], 1);
}

struct MultiInputGuardedHost {
    small_path: PathBuf,
    small_len: u64,
    sparse_path: PathBuf,
    sparse_len: u64,
    forbidden_hole_start: u64,
    forbidden_hole_end: u64,
    sparse_bytes_read: AtomicU64,
}

impl Host for MultiInputGuardedHost {
    fn input_len(&self, index: usize) -> io::Result<u64> {
        match index {
            0 => Ok(self.small_len),
            1 => Ok(self.sparse_len),
            _ => Err(io::ErrorKind::InvalidInput.into()),
        }
    }

    fn read_at(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let path = match index {
            0 => &self.small_path,
            1 => {
                let end = offset.checked_add(buffer.len() as u64).unwrap();
                assert!(
                    end <= self.forbidden_hole_start || offset >= self.forbidden_hole_end,
                    "read [{offset}, {end}) overlapped sparse hole [{}, {})",
                    self.forbidden_hole_start,
                    self.forbidden_hole_end
                );
                self.sparse_bytes_read
                    .fetch_add(buffer.len() as u64, Ordering::Relaxed);
                &self.sparse_path
            }
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        };
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(offset))?;
        io::Read::read_exact(&mut file, buffer)
    }

    fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
        panic!("unexpected scratch create({name:?})");
    }

    fn scratch(&self, _name: &str) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn rename(&self, _from: &str, _to: &str) -> io::Result<()> {
        Ok(())
    }

    fn remove(&self, _name: &str) -> io::Result<()> {
        Ok(())
    }

    fn progress(&self, _completed: u32, _total: u32) -> io::Result<()> {
        Ok(())
    }

    fn workers(&self) -> usize {
        1
    }
}

struct CountingSink {
    written: u64,
}

impl Write for CountingSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.written += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_sparse_three_page_book(path: &Path, page1_stream_bytes: u64) -> SparsePdfLayout {
    let mut file = File::create(path).unwrap();
    let mut pos: u64 = 0;
    let mut offsets = [0u64; 13];

    write_at(&mut file, &mut pos, b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");

    offsets[1] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
    );

    offsets[2] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"2 0 obj\n<< /Type /Pages /Kids [3 0 R 5 0 R 11 0 R] /Count 3 >>\nendobj\n",
    );

    offsets[3] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Contents 4 0 R >>\nendobj\n",
    );

    offsets[4] = pos;
    let stream_header = format!("4 0 obj\n<< /Length {page1_stream_bytes} >>\nstream\n");
    write_at(&mut file, &mut pos, stream_header.as_bytes());
    let hole_start = pos;
    pos += page1_stream_bytes - 1;
    let hole_end = pos;
    write_at(&mut file, &mut pos, &[0x20]);
    write_at(&mut file, &mut pos, b"\nendstream\nendobj\n");

    offsets[5] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"5 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Contents 6 0 R /Annots [7 0 R 9 0 R] >>\nendobj\n",
    );

    let p2_content = b"q 0.5 g 10 10 20 20 re f Q";
    offsets[6] = pos;
    write_at(
        &mut file,
        &mut pos,
        format!("6 0 obj\n<< /Length {} >>\nstream\n", p2_content.len()).as_bytes(),
    );
    write_at(&mut file, &mut pos, p2_content);
    write_at(&mut file, &mut pos, b"\nendstream\nendobj\n");

    offsets[7] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"7 0 obj\n<< /Type /Annot /Subtype /FreeText /Rect [10 10 100 40] /Contents (Non-empty AP) /AP << /N 8 0 R >> >>\nendobj\n",
    );

    let ap_content = b"0 0 1 rg 0 0 90 30 re f";
    offsets[8] = pos;
    write_at(
        &mut file,
        &mut pos,
        format!(
            "8 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 90 30] /Length {} >>\nstream\n",
            ap_content.len()
        )
        .as_bytes(),
    );
    write_at(&mut file, &mut pos, ap_content);
    write_at(&mut file, &mut pos, b"\nendstream\nendobj\n");

    offsets[9] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"9 0 obj\n<< /Type /Annot /Subtype /FreeText /Rect [10 50 100 80] /Contents (Empty AP) /AP << /N 10 0 R >> >>\nendobj\n",
    );

    offsets[10] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"10 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 0 0] /Length 0 >>\nstream\n\nendstream\nendobj\n",
    );

    offsets[11] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"11 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 418.08 595.28] /Resources << >> /Contents 12 0 R >>\nendobj\n",
    );

    let p3_content = b"q 0.25 g 5 5 10 10 re f Q";
    offsets[12] = pos;
    write_at(
        &mut file,
        &mut pos,
        format!("12 0 obj\n<< /Length {} >>\nstream\n", p3_content.len()).as_bytes(),
    );
    write_at(&mut file, &mut pos, p3_content);
    write_at(&mut file, &mut pos, b"\nendstream\nendobj\n");

    let xref_start = pos;
    let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len());
    for &offset in &offsets[1..] {
        xref.push_str(&format!("{offset:010} 00000 n \n"));
    }
    xref.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_start}\n%%EOF\n",
        offsets.len()
    ));
    write_at(&mut file, &mut pos, xref.as_bytes());
    file.flush().unwrap();

    SparsePdfLayout {
        total_len: pos,
        xref_start,
        hole_start,
        hole_end,
    }
}

fn write_sparse_multi_stream_pdf(path: &Path, stream_bytes: u64, page_count: usize) -> u64 {
    let mut file = File::create(path).unwrap();
    let mut pos: u64 = 0;
    let total_objects = 2 + page_count * 2;
    let mut offsets = vec![0u64; total_objects + 1];

    write_at(&mut file, &mut pos, b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
    offsets[1] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
    );

    let kids = (0..page_count)
        .map(|i| format!("{} 0 R", 3 + i * 2))
        .collect::<Vec<_>>()
        .join(" ");
    offsets[2] = pos;
    write_at(
        &mut file,
        &mut pos,
        format!("2 0 obj\n<< /Type /Pages /Kids [{kids}] /Count {page_count} >>\nendobj\n")
            .as_bytes(),
    );

    for i in 0..page_count {
        let page_id = 3 + i * 2;
        let stream_id = page_id + 1;
        offsets[page_id] = pos;
        write_at(
            &mut file,
            &mut pos,
            format!(
                "{page_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Contents {stream_id} 0 R >>\nendobj\n"
            )
            .as_bytes(),
        );
        offsets[stream_id] = pos;
        write_at(
            &mut file,
            &mut pos,
            format!("{stream_id} 0 obj\n<< /Length {stream_bytes} >>\nstream\n").as_bytes(),
        );
        pos += stream_bytes - 1;
        write_at(&mut file, &mut pos, &[0x20]);
        write_at(&mut file, &mut pos, b"\nendstream\nendobj\n");
    }

    let xref_start = pos;
    let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len());
    for &offset in &offsets[1..] {
        xref.push_str(&format!("{offset:010} 00000 n \n"));
    }
    xref.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_start}\n%%EOF\n",
        offsets.len()
    ));
    write_at(&mut file, &mut pos, xref.as_bytes());
    file.flush().unwrap();
    pos
}

fn write_sparse_unreferenced_padding_pdf(path: &Path, padding_bytes: u64) -> u64 {
    let mut file = File::create(path).unwrap();
    let mut pos: u64 = 0;
    let mut offsets = [0u64; 6];

    write_at(&mut file, &mut pos, b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
    offsets[1] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
    );
    offsets[2] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
    );
    offsets[3] = pos;
    write_at(
        &mut file,
        &mut pos,
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Contents 4 0 R >>\nendobj\n",
    );
    let content = b"q 0 0 100 100 re f Q";
    offsets[4] = pos;
    write_at(
        &mut file,
        &mut pos,
        format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes(),
    );
    write_at(&mut file, &mut pos, content);
    write_at(&mut file, &mut pos, b"\nendstream\nendobj\n");
    offsets[5] = pos;
    write_at(
        &mut file,
        &mut pos,
        format!("5 0 obj\n<< /Length {padding_bytes} >>\nstream\n").as_bytes(),
    );
    pos += padding_bytes - 1;
    write_at(&mut file, &mut pos, &[0x20]);
    write_at(&mut file, &mut pos, b"\nendstream\nendobj\n");

    let xref_start = pos;
    let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len());
    for &offset in &offsets[1..] {
        xref.push_str(&format!("{offset:010} 00000 n \n"));
    }
    xref.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_start}\n%%EOF\n",
        offsets.len()
    ));
    write_at(&mut file, &mut pos, xref.as_bytes());
    file.flush().unwrap();
    pos
}

#[test]
fn assemble_pages_and_combine_stream_over_512mib_desktop_pdfs() {
    use evb_pdf_page_ops::structure::Selection;

    let dir = TempDir::new("assemble-large");
    let one_page_path = dir.path().join("text-popup-one-page.pdf");
    let one_page_bytes = minimal_pdf(
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        &[
            (
                3,
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Annots [4 0 R] >>",
            ),
            (
                4,
                "<< /Type /Annot /Subtype /Text /Rect [72 680 96 704] /NM (evb-text-parent) /Contents (Popup parent note) /Popup 5 0 R >>",
            ),
            (
                5,
                "<< /Type /Annot /Subtype /Popup /Rect [100 560 340 700] /Parent 4 0 R /Contents (Popup parent note) >>",
            ),
        ],
    );
    fs::write(&one_page_path, &one_page_bytes).unwrap();

    // 1. Over-722 MiB book where page 1 holds an oversize sparse stream (excluded by 2-z),
    //    mirroring exact-pdf largePdfAnnotationSave assembly.
    let large_book_path = dir.path().join("book-722mib.pdf");
    let book_layout = write_sparse_three_page_book(&large_book_path, 722_200_000);
    assert!(book_layout.total_len > 722_178_517);

    let guarded = MultiInputGuardedHost {
        small_path: one_page_path.clone(),
        small_len: one_page_bytes.len() as u64,
        sparse_path: large_book_path.clone(),
        sparse_len: book_layout.total_len,
        forbidden_hole_start: book_layout.hole_start + 128 * 1024,
        forbidden_hole_end: book_layout.hole_end - 128 * 1024,
        sparse_bytes_read: AtomicU64::new(0),
    };
    let assemble_op = Operation::AssemblePages {
        primary: Some(0),
        selections: vec![
            Selection {
                input: 0,
                range: Some("1".into()),
            },
            Selection {
                input: 1,
                range: Some("2-z".into()),
            },
        ],
        coalesce: false,
    };
    let sources = [
        (evb_pdf_page_ops::job_source(&guarded, 0), guarded.small_len),
        (
            evb_pdf_page_ops::job_source(&guarded, 1),
            guarded.sparse_len,
        ),
    ];
    let mut assembled_bytes = Vec::new();
    let report = execute_sources(&assemble_op, &sources, &mut assembled_bytes).unwrap();
    assert_eq!(report.page_count, 3);
    assert!(report.warnings.is_empty());
    assert!(
        guarded.sparse_bytes_read.load(Ordering::Relaxed) < 1024 * 1024,
        "assemble-pages must not touch excluded sparse hole, read {} bytes",
        guarded.sparse_bytes_read.load(Ordering::Relaxed)
    );

    // Check output structure, Text+Popup link, non-empty vs empty /AP handling, and exact real spelling.
    let check_report = execute_sources(
        &Operation::Check,
        &[(assembled_bytes.as_slice(), assembled_bytes.len() as u64)],
        &mut io::sink(),
    )
    .unwrap();
    assert_eq!(check_report.page_count, 3);
    assert!(check_report.warnings.is_empty());
    let assembled_text = String::from_utf8_lossy(&assembled_bytes);
    assert!(
        assembled_text.contains("418.08"),
        "expected exact MediaBox real spelling 418.08 to be preserved"
    );
    // Verify Text + Popup bidirectional references survived assembly on page 1.
    assert!(assembled_text.contains("/Subtype/Text"));
    assert!(assembled_text.contains("/NM(evb-text-parent)"));
    assert!(assembled_text.contains("/Subtype/Popup"));
    let text_obj_start = assembled_text
        .find("/Subtype/Text")
        .expect("Text annotation missing");
    let text_obj_end = assembled_text[text_obj_start..]
        .find("endobj")
        .expect("Text annotation endobj missing")
        + text_obj_start;
    let text_obj_header_start = assembled_text[..text_obj_start]
        .rfind(" 0 obj")
        .expect("Text annotation obj header missing");
    let text_num_start = assembled_text[..text_obj_header_start]
        .rfind('\n')
        .map_or(0, |i| i + 1);
    let text_obj_num = &assembled_text[text_num_start..text_obj_header_start];
    let text_obj_body = &assembled_text[text_obj_start..text_obj_end];
    let popup_ref_pos = text_obj_body
        .find("/Popup ")
        .expect("Text annotation missing /Popup");
    let popup_ref_tail = &text_obj_body[popup_ref_pos + 7..];
    let popup_obj_num = popup_ref_tail
        .split_whitespace()
        .next()
        .expect("Popup object number missing");
    let popup_header = format!("\n{popup_obj_num} 0 obj\n");
    let popup_start = assembled_text
        .find(&popup_header)
        .expect("Popup object missing");
    let popup_end = assembled_text[popup_start..]
        .find("endobj")
        .expect("Popup endobj missing")
        + popup_start;
    let popup_body = &assembled_text[popup_start..popup_end];
    assert!(
        popup_body.contains(&format!("/Parent {text_obj_num} 0 R")),
        "Popup missing /Parent {text_obj_num} 0 R: {popup_body}"
    );
    // Verify non-empty imported /AP is preserved while zero-byte imported /AP is stripped.
    let kept_pos = assembled_text
        .find("(Non-empty AP)")
        .expect("Non-empty AP annot missing");
    let kept_start = assembled_text[..kept_pos].rfind(" 0 obj").unwrap();
    let kept_end = assembled_text[kept_pos..].find("endobj").unwrap() + kept_pos;
    assert!(
        assembled_text[kept_start..kept_end].contains("/AP"),
        "non-empty imported /AP stream must be preserved"
    );
    let stripped_pos = assembled_text
        .find("(Empty AP)")
        .expect("Empty AP annot missing");
    let stripped_start = assembled_text[..stripped_pos].rfind(" 0 obj").unwrap();
    let stripped_end = assembled_text[stripped_pos..].find("endobj").unwrap() + stripped_pos;
    assert!(
        !assembled_text[stripped_start..stripped_end].contains("/AP"),
        "zero-byte imported /AP stream must be stripped"
    );

    // Selecting the page that owns the 722 MiB single stream still fails closed with too-large
    // without touching its sparse hole.
    let select_oversize_stream = Operation::AssemblePages {
        primary: Some(0),
        selections: vec![
            Selection {
                input: 0,
                range: Some("1".into()),
            },
            Selection {
                input: 1,
                range: Some("1".into()),
            },
        ],
        coalesce: false,
    };
    let err = execute_sources(&select_oversize_stream, &sources, &mut io::sink()).unwrap_err();
    let native = err
        .downcast_ref::<NativeError>()
        .expect("single-stream > 512 MiB must return NativeError::TooLarge");
    assert_eq!(native.code, NativeErrorCode::TooLarge);

    // 2. Full job-level protocol check on the 722 MiB sparse book.
    let scratch = dir.path().join("scratch-assemble-722mib");
    let ev = run_job(
        &[&one_page_path, &large_book_path],
        &scratch,
        json!({
            "kind": "pdf-structure",
            "options": {
                "kind": "assemble-pages",
                "primary": 0,
                "selections": [
                    { "input": 0, "range": "1" },
                    { "input": 1, "range": "2-z" }
                ],
                "coalesce": false
            }
        }),
    );
    assert_eq!(ev["type"], "result", "assemble 722 MiB: {ev}");
    assert_eq!(ev["result"]["report"]["pageCount"], 3);
    let out_path = scratch.join(ev["result"]["output"].as_str().unwrap());
    let out_check = run_job(
        &[&out_path],
        &dir.path().join("scratch-check-722mib"),
        json!({ "kind": "pdf-structure", "options": { "kind": "check" } }),
    );
    assert_eq!(out_check["type"], "result", "{out_check}");
    assert_eq!(out_check["result"]["report"]["pageCount"], 3);
    assert_eq!(out_check["result"]["report"]["warnings"], json!([]));

    // 3. Multi-stream > 600 MiB total selected payload (two 300 MiB streams, each under 512 MiB)
    //    streams cleanly past the 512 MiB whole-file ceiling without eager buffering.
    let multi_stream_path = dir.path().join("multi-stream-600mib.pdf");
    let multi_len = write_sparse_multi_stream_pdf(&multi_stream_path, 300 * 1024 * 1024, 2);
    assert!(multi_len > 600 * 1024 * 1024);
    let multi_file = File::open(&multi_stream_path).unwrap();
    let one_file = File::open(&one_page_path).unwrap();
    let mut counting_sink = CountingSink { written: 0 };
    let multi_report = execute_sources(
        &Operation::AssemblePages {
            primary: Some(0),
            selections: vec![
                Selection {
                    input: 0,
                    range: None,
                },
                Selection {
                    input: 1,
                    range: None,
                },
            ],
            coalesce: false,
        },
        &[
            (one_file, one_page_bytes.len() as u64),
            (multi_file, multi_len),
        ],
        &mut counting_sink,
    )
    .unwrap();
    assert_eq!(multi_report.page_count, 3);
    assert!(multi_report.warnings.is_empty());
    assert!(counting_sink.written > 600 * 1024 * 1024);

    // 4. Production images-to-pdf (pdf::combine) streams a > 512 MiB PDF input without eager buffering.
    let padded_path = dir.path().join("padded-520mib.pdf");
    let padded_len = write_sparse_unreferenced_padding_pdf(&padded_path, 520 * 1024 * 1024);
    assert!(padded_len > 520 * 1024 * 1024);
    let combine_scratch = dir.path().join("scratch-combine-520mib");
    let combine_ev = run_job(
        &[&one_page_path, &padded_path],
        &combine_scratch,
        json!({
            "kind": "images-to-pdf",
            "options": {
                "names": ["text-popup-one-page.pdf", "padded-520mib.pdf"]
            }
        }),
    );
    assert_eq!(
        combine_ev["type"], "result",
        "combine 520 MiB: {combine_ev}"
    );
    assert_eq!(combine_ev["result"]["report"]["pageCount"], 2);
    let combined_path = combine_scratch.join(combine_ev["result"]["output"].as_str().unwrap());
    let combined_check = run_job(
        &[&combined_path],
        &dir.path().join("scratch-check-combined"),
        json!({ "kind": "pdf-structure", "options": { "kind": "check" } }),
    );
    assert_eq!(combined_check["type"], "result", "{combined_check}");
    assert_eq!(combined_check["result"]["report"]["pageCount"], 2);
    assert_eq!(combined_check["result"]["report"]["warnings"], json!([]));
}

fn build_field_register_over_512mib(path: &Path) -> u64 {
    let page_count = 129usize;
    let width = 2048usize;
    let height = 2048usize;
    let img_len = width * height;
    let mut sheet = vec![255u8; img_len];
    for y in (0..height).step_by(64) {
        for x in 64..(width - 64) {
            sheet[y * width + x] = 180;
        }
    }

    let mut out = io::BufWriter::with_capacity(4 * 1024 * 1024, File::create(path).unwrap());
    let mut pos: u64 = 0;
    let total_objs = 2 + page_count * 3;
    let mut offsets = vec![0u64; total_objs + 1];

    let write_bytes = |out: &mut io::BufWriter<File>, pos: &mut u64, data: &[u8]| {
        out.write_all(data).unwrap();
        *pos += data.len() as u64;
    };

    write_bytes(&mut out, &mut pos, b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
    offsets[1] = pos;
    write_bytes(
        &mut out,
        &mut pos,
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
    );

    let kids = (0..page_count)
        .map(|i| format!("{} 0 R", 3 + i * 3))
        .collect::<Vec<_>>()
        .join(" ");
    offsets[2] = pos;
    let pages_obj =
        format!("2 0 obj\n<< /Type /Pages /Kids [{kids}] /Count {page_count} >>\nendobj\n");
    write_bytes(&mut out, &mut pos, pages_obj.as_bytes());

    let content = b"q 512 0 0 512 0 0 cm /Im0 Do Q";
    for i in 0..page_count {
        let page_id = 3 + i * 3;
        let content_id = page_id + 1;
        let image_id = page_id + 2;

        offsets[page_id] = pos;
        let page_obj = format!(
            "{page_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 512 512] /Resources << /XObject << /Im0 {image_id} 0 R >> >> /Contents {content_id} 0 R >>\nendobj\n"
        );
        write_bytes(&mut out, &mut pos, page_obj.as_bytes());

        offsets[content_id] = pos;
        let content_obj = format!(
            "{content_id} 0 obj\n<< /Length {} >>\nstream\n",
            content.len()
        );
        write_bytes(&mut out, &mut pos, content_obj.as_bytes());
        write_bytes(&mut out, &mut pos, content);
        write_bytes(&mut out, &mut pos, b"\nendstream\nendobj\n");

        for x in 100..200 {
            sheet[32 * width + x] = (i % 200) as u8;
        }
        offsets[image_id] = pos;
        let img_header = format!(
            "{image_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {img_len} >>\nstream\n"
        );
        write_bytes(&mut out, &mut pos, img_header.as_bytes());
        write_bytes(&mut out, &mut pos, &sheet);
        write_bytes(&mut out, &mut pos, b"\nendstream\nendobj\n");
    }

    let xref_start = pos;
    let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len());
    for &off in &offsets[1..] {
        xref.push_str(&format!("{off:010} 00000 n \n"));
    }
    xref.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_start}\n%%EOF\n",
        offsets.len()
    ));
    write_bytes(&mut out, &mut pos, xref.as_bytes());
    out.flush().unwrap();
    pos
}

#[test]
fn file_backed_structural_optimize_over_512mib_matches_inspection() {
    let dir = TempDir::new("optimize-541mb");
    let pdf_path = dir.path().join("field-register-129p.pdf");
    let total_bytes = build_field_register_over_512mib(&pdf_path);
    assert!(
        total_bytes > 536_870_912,
        "expected > 512 MiB, got {total_bytes}"
    );

    // 1. Inspection recommends BalancedScanned on desktop for > 512 MiB scanned multi-stream PDFs.
    let inspect_ev = run_job(
        &[&pdf_path],
        &dir.path().join("scratch-inspect"),
        json!({
            "kind": "pdf-operation",
            "options": { "operation": "inspectPdfOptimize" }
        }),
    );
    assert_eq!(inspect_ev["type"], "result", "inspect: {inspect_ev}");
    let inspect_data = &inspect_ev["result"]["report"]["data"];
    assert_eq!(inspect_data["pageCount"], 129);
    assert_eq!(inspect_data["recommendedPreset"], "balancedScanned");

    // 2. Structural-only optimize succeeds over 512 MiB and shrinks strictly while preserving pages and pixels.
    let structural_scratch = dir.path().join("scratch-structural");
    let structural_ev = run_job(
        &[&pdf_path],
        &structural_scratch,
        json!({
            "kind": "optimize",
            "options": {
                "preset": "custom",
                "settings": { "mode": "lossless", "losslessImageOptimization": false }
            }
        }),
    );
    assert_eq!(
        structural_ev["type"], "result",
        "structural optimize: {structural_ev}"
    );
    let structural_report = &structural_ev["result"]["report"];
    assert_eq!(structural_report["outcome"], "ready");
    assert_eq!(structural_report["pageCount"], 129);
    assert_eq!(structural_report["originalBytes"], total_bytes);
    let optimized_bytes = structural_report["optimizedBytes"].as_u64().unwrap();
    assert!(
        optimized_bytes < 5_000_000,
        "expected drastic structural compression from 541 MB, got {optimized_bytes}"
    );
    let optimized_path =
        structural_scratch.join(structural_ev["result"]["output"].as_str().unwrap());
    let checked = run_job(
        &[&optimized_path],
        &dir.path().join("scratch-check-opt"),
        json!({ "kind": "pdf-structure", "options": { "kind": "check" } }),
    );
    assert_eq!(checked["type"], "result", "check optimized: {checked}");
    assert_eq!(checked["result"]["report"]["pageCount"], 129);
    assert_eq!(checked["result"]["report"]["warnings"], json!([]));

    // Verify rendered pixels on first and last page match the source exactly.
    for page in [1u32, 129u32] {
        let render_job = json!({
            "kind": "pdf-operation",
            "options": {
                "operation": "renderPageTile",
                "pages": [page],
                "payload": {
                    "width": 512,
                    "height": 512,
                    "opaque": true,
                    "matrix": [1.0, 0.0, 0.0, -1.0, 0.0, 512.0],
                    "slice": { "intent": "none" }
                }
            }
        });
        let src_tile_scratch = dir.path().join(format!("scratch-src-tile-{page}"));
        let opt_tile_scratch = dir.path().join(format!("scratch-opt-tile-{page}"));
        let src_tile = run_job(&[&pdf_path], &src_tile_scratch, render_job.clone());
        let opt_tile = run_job(&[&optimized_path], &opt_tile_scratch, render_job);
        assert_eq!(src_tile["type"], "result", "src tile p{page}: {src_tile}");
        assert_eq!(opt_tile["type"], "result", "opt tile p{page}: {opt_tile}");
        let src_bytes =
            fs::read(src_tile_scratch.join(src_tile["result"]["output"].as_str().unwrap()))
                .unwrap();
        let opt_bytes =
            fs::read(opt_tile_scratch.join(opt_tile["result"]["output"].as_str().unwrap()))
                .unwrap();
        assert_eq!(
            src_bytes, opt_bytes,
            "page {page} rendered pixels must match"
        );
    }

    // 3. The Lossless preset also succeeds on the same > 512 MiB book.
    let lossless_scratch = dir.path().join("scratch-lossless");
    let lossless_ev = run_job(
        &[&pdf_path],
        &lossless_scratch,
        json!({
            "kind": "optimize",
            "options": { "preset": "lossless" }
        }),
    );
    assert_eq!(
        lossless_ev["type"], "result",
        "lossless preset: {lossless_ev}"
    );
    assert_eq!(lossless_ev["result"]["report"]["outcome"], "ready");
    assert_eq!(lossless_ev["result"]["report"]["pageCount"], 129);

    // 4. Inspection omits recommendedPreset when a single stream exceeds 512 MiB and cannot be optimized.
    let single_stream_path = dir.path().join("oversize-single-stream.pdf");
    write_sparse_single_stream_pdf(&single_stream_path, 513 * 1024 * 1024, false);
    let single_inspect = run_job(
        &[&single_stream_path],
        &dir.path().join("scratch-single-inspect"),
        json!({
            "kind": "pdf-operation",
            "options": { "operation": "inspectPdfOptimize" }
        }),
    );
    assert_eq!(single_inspect["type"], "result", "{single_inspect}");
    assert!(
        single_inspect["result"]["report"]["data"]
            .get("recommendedPreset")
            .is_none(),
        "single-stream > 512 MiB must not recommend a preset: {single_inspect}"
    );
}
