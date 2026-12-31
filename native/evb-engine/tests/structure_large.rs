use evb_engine::{run, Control};
use evb_native_support::{job::Host, NativeError, NativeErrorCode};
use evb_pdf_page_ops::structure::{execute_sources, Operation};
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
    assert!(
        guarded.bytes_read.load(Ordering::Relaxed) < 1024 * 1024,
        "expected tiny positional reads across page-count+check, got {} bytes",
        guarded.bytes_read.load(Ordering::Relaxed)
    );

    // 2. Prove remaining eager structure ops reject oversize BEFORE reading any bytes,
    //    and file-backed streaming ops reject oversize single streams without touching the sparse hole.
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

    // 4. Incremental annotation append (mirrors desktopQpdfWasm.test.ts save flow).
    let appended_len = append_incremental_annotation(&pdf_path, layout.xref_start);
    assert!(appended_len > layout.total_len);
    for job in [
        json!({ "kind": "pdf-structure", "options": { "kind": "page-count" } }),
        json!({ "kind": "pdf-structure", "options": { "kind": "check" } }),
    ] {
        let ev = run_job(&[&pdf_path], &scratch, job);
        assert_eq!(ev["type"], "result", "post-append: {ev}");
        assert_eq!(ev["result"]["report"]["pageCount"], 1);
        assert_eq!(ev["result"]["report"]["warnings"], json!([]));
    }

    // 5. Oversize rewrite/repair/lossless/optimize-rewrite raise typed 'too-large'
    //    and leave no output file in scratch.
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

    // 5b. Optimize refuses a single stream above 512 MiB with typed 'too-large' and leaves no output.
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
    for scratch in fs::read_dir(&opt_scratch).unwrap() {
        assert!(!scratch.unwrap().path().join("output").exists());
    }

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
fn combine_streams_over_512mib_desktop_pdf() {
    let dir = TempDir::new("combine-large");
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

    // Production images-to-pdf (pdf::combine) streams a > 512 MiB PDF input without eager buffering.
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

    // 1. Inspection recommends by content, as for smaller files.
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

    // 3. The presets that redraw whole pages and the lossless one succeed on the same > 512 MiB book.
    for (preset, replaced) in [
        ("balancedScanned", 129),
        ("blackAndWhite", 129),
        ("lossless", 0),
    ] {
        let scratch = dir.path().join(format!("scratch-{preset}"));
        let ev = run_job(
            &[&pdf_path],
            &scratch,
            json!({ "kind": "optimize", "options": { "preset": preset } }),
        );
        assert_eq!(ev["type"], "result", "{preset}: {ev}");
        let report = &ev["result"]["report"];
        assert_eq!(report["outcome"], "ready", "{preset}: {ev}");
        assert_eq!(report["pageCount"], 129, "{preset}: {ev}");
        assert_eq!(
            report["diagnostics"]["replacedPages"], replaced,
            "{preset}: {ev}"
        );
        let output = scratch.join(ev["result"]["output"].as_str().unwrap());
        for tail in ["opt-raster-tail", "opt-pass0-tail"] {
            assert!(!output.with_file_name(tail).exists(), "{preset}: {tail}");
        }
    }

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
