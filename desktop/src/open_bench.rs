//! Five-point benchmark for opening a PDF to its first sharp page.
//! Test-only: no user setting and no production binary impact.
//!
//! Run with `evb-engine` beside the test binary:
//! `cargo test --bin evb-viewer-next -- --ignored --nocapture open_bench::bench_open_first_page`

use crate::{
    application::grant::Grant,
    engine::{self, Reply, Request, ViewProcess},
    shell::settings::Settings,
    store::Store,
    viewport::{Opened, Readers, rgba_to_bgra},
    workspace::recent::Recent,
};
use serde_json::json;
use std::{
    fs,
    io::Write,
    path::Path,
    sync::mpsc,
    time::{Duration, Instant},
};

const PAGE_COUNTS: [usize; 3] = [1, 200, 2_000];
const TILE_SIDE: u32 = 512;
const VIEWPORT_W: u32 = 1200;
const VIEWPORT_H: u32 = 800;
const BOOKMARKS: usize = 20;

fn push_pdf_obj(out: &mut Vec<u8>, offsets: &mut Vec<usize>, body: &[u8]) -> u32 {
    let id = offsets.len() as u32;
    offsets.push(out.len());
    let _ = write!(out, "{id} 0 obj\n");
    out.extend_from_slice(body);
    out.extend_from_slice(b"\nendobj\n");
    id
}

/// Writes a deterministic synthetic PDF with `page_count` pages, balanced page tree
/// (fan-out 16), real vector content on every page, `/PageLabels`, `/OpenAction`, and
/// `/Outlines` bookmarks so opening exercises the real metadata and raster paths.
pub(crate) fn write_synthetic_pdf(path: &Path, page_count: usize) -> std::io::Result<u64> {
    assert!(page_count >= 1, "synthetic PDF needs at least one page");
    let mut out = Vec::with_capacity(page_count * 192 + 4096);
    out.extend_from_slice(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n");
    let mut offsets: Vec<usize> = vec![0]; // 1-based object table; index 0 is free object 0.

    // Reserve object 1 for Catalog and object 2 for root /Pages.
    let catalog_id = 1u32;
    let root_pages_id = 2u32;
    offsets.push(0); // placeholder for 1
    offsets.push(0); // placeholder for 2

    // Shared content stream so every page draws real dark shapes on white paper.
    let stream = b"q 0.15 0.25 0.55 rg 36 700 540 48 re f 0.1 0.1 0.1 rg 36 620 420 12 re f 36 590 480 12 re f 36 560 360 12 re f Q";
    let content_body = format!(
        "<< /Length {} >>\nstream\n{}\nendstream",
        stream.len(),
        std::str::from_utf8(stream).unwrap()
    );
    let content_id = push_pdf_obj(&mut out, &mut offsets, content_body.as_bytes());
    let resources_id = push_pdf_obj(&mut out, &mut offsets, b"<< >>");

    // Build page objects in chunks of 16 under intermediate /Pages nodes when large.
    let mut page_ids = Vec::with_capacity(page_count);
    let mut top_kids = Vec::new();
    let fanout = 16usize;
    if page_count <= fanout {
        for _ in 0..page_count {
            let page_body = format!(
                "<< /Type /Page /Parent {root_pages_id} 0 R /MediaBox [0 0 612 792] /CropBox [0 0 612 792] /Resources {resources_id} 0 R /Contents {content_id} 0 R >>"
            );
            let id = push_pdf_obj(&mut out, &mut offsets, page_body.as_bytes());
            page_ids.push(id);
            top_kids.push(id);
        }
    } else {
        let mut remaining = page_count;
        while remaining > 0 {
            let batch = remaining.min(fanout);
            remaining -= batch;
            let branch_id = offsets.len() as u32;
            offsets.push(0); // placeholder for intermediate /Pages
            let mut kids = Vec::with_capacity(batch);
            for _ in 0..batch {
                let page_body = format!(
                    "<< /Type /Page /Parent {branch_id} 0 R /MediaBox [0 0 612 792] /CropBox [0 0 612 792] /Resources {resources_id} 0 R /Contents {content_id} 0 R >>"
                );
                let id = push_pdf_obj(&mut out, &mut offsets, page_body.as_bytes());
                page_ids.push(id);
                kids.push(id);
            }
            let kids_ref: String = kids
                .iter()
                .map(|id| format!("{id} 0 R"))
                .collect::<Vec<_>>()
                .join(" ");
            offsets[branch_id as usize] = out.len();
            let _ = write!(
                &mut out,
                "{branch_id} 0 obj\n<< /Type /Pages /Parent {root_pages_id} 0 R /Count {batch} /Kids [{kids_ref}] >>\nendobj\n"
            );
            top_kids.push(branch_id);
        }
    }

    // Write root /Pages (object 2).
    let top_kids_ref: String = top_kids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    offsets[root_pages_id as usize] = out.len();
    let _ = write!(
        &mut out,
        "{root_pages_id} 0 obj\n<< /Type /Pages /Count {page_count} /Kids [{top_kids_ref}] >>\nendobj\n"
    );

    // Add /Outlines with BOOKMARKS entries to exercise outline exclusion on open.
    let outline_root_id = offsets.len() as u32;
    offsets.push(0);
    let mut item_ids = Vec::with_capacity(BOOKMARKS);
    for _ in 0..BOOKMARKS {
        let id = offsets.len() as u32;
        offsets.push(0);
        item_ids.push(id);
    }
    for (idx, &id) in item_ids.iter().enumerate() {
        let target_page = page_ids[(idx * page_count / BOOKMARKS).min(page_count - 1)];
        let prev = idx
            .checked_sub(1)
            .map(|p| format!(" /Prev {} 0 R", item_ids[p]))
            .unwrap_or_default();
        let next = item_ids
            .get(idx + 1)
            .map(|n| format!(" /Next {n} 0 R"))
            .unwrap_or_default();
        offsets[id as usize] = out.len();
        let _ = write!(
            &mut out,
            "{id} 0 obj\n<< /Title (Section {idx}) /Parent {outline_root_id} 0 R{prev}{next} /Dest [{target_page} 0 R /Fit] >>\nendobj\n"
        );
    }
    offsets[outline_root_id as usize] = out.len();
    let _ = write!(
        &mut out,
        "{outline_root_id} 0 obj\n<< /Type /Outlines /Count {BOOKMARKS} /First {} 0 R /Last {} 0 R >>\nendobj\n",
        item_ids[0],
        item_ids[BOOKMARKS - 1]
    );

    // /PageLabels: Roman numerals for page 1, decimal starting at 1 for the rest (if > 1).
    let labels_id = if page_count > 1 {
        push_pdf_obj(
            &mut out,
            &mut offsets,
            b"<< /Nums [0 << /S /r >> 1 << /S /D /St 1 >>] >>",
        )
    } else {
        push_pdf_obj(&mut out, &mut offsets, b"<< /Nums [0 << /S /D /St 1 >>] >>")
    };

    // Write /Catalog (object 1) with /OpenAction pointing to page 1.
    let first_page_id = page_ids[0];
    offsets[catalog_id as usize] = out.len();
    let _ = write!(
        &mut out,
        "{catalog_id} 0 obj\n<< /Type /Catalog /Pages {root_pages_id} 0 R /PageLabels {labels_id} 0 R /Outlines {outline_root_id} 0 R /OpenAction [{first_page_id} 0 R /Fit] >>\nendobj\n"
    );

    let xref_offset = out.len();
    let total_objects = offsets.len();
    let _ = write!(&mut out, "xref\n0 {total_objects}\n0000000000 65535 f \n");
    for &offset in &offsets[1..] {
        let _ = write!(&mut out, "{offset:010} 00000 n \n");
    }
    let _ = write!(
        &mut out,
        "trailer\n<< /Size {total_objects} /Root {catalog_id} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
    );

    fs::write(path, &out)?;
    Ok(out.len() as u64)
}

#[derive(Clone, Copy, Debug, Default)]
struct Sample {
    entry_to_profile_ms: f64,
    geometry_ms: f64,
    catalog_ms: f64,
    grant_to_meta_ms: f64,
    view_open_ack_ms: f64,
    prepare_to_first_tile_ms: f64,
    first_tile_to_viewport_ms: f64,
    full_open_ms: f64,
    run_spawns: usize,
    view_spawns: usize,
    total_spawns: usize,
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn median_and_worst(values: &mut [f64]) -> (f64, f64) {
    values.sort_by(|a, b| a.total_cmp(b));
    let median = values[values.len() / 2];
    let worst = *values.last().unwrap_or(&0.0);
    (median, worst)
}

fn maybe_drop_file_cache(path: &Path) {
    if std::env::var_os("EVB_OPEN_BENCH_COLD").is_none() {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        if let Ok(file) = fs::File::open(path) {
            // SAFETY: valid open file descriptor; offset 0, len 0 means the entire file.
            unsafe {
                let _ = libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = path;
}

fn measure_once(pdf: &Path, profile_root: &Path) -> Sample {
    maybe_drop_file_cache(pdf);
    // 1. Process entry -> profile ready (settings, store, recent).
    let t0 = Instant::now();
    let _settings = Settings::load(Some(profile_root));
    let _store = Store::open(&profile_root.join("store")).expect("open bench store");
    let _recent = Recent::load(Some(profile_root), true).expect("load bench recent");
    let entry_to_profile_ms = ms(t0.elapsed());

    // 2. Grant -> geometry & catalog complete (separately, before O1).
    let t_grant = Instant::now();
    let grant = Grant::acquire(pdf.to_path_buf()).expect("acquire grant");
    let t_geo = Instant::now();
    let sizes = engine::read_page_sizes(&grant.path).expect("read page sizes");
    let geometry_ms = ms(t_geo.elapsed());
    let t_cat = Instant::now();
    let _catalog = engine::read_pdf_catalog(&grant.path).expect("read opening catalog");
    let catalog_ms = ms(t_cat.elapsed());
    let grant_to_meta_ms = ms(t_grant.elapsed());
    assert!(!sizes.pages.is_empty());

    // 3. View process launch -> Open acknowledged.
    let revision = engine::file_revision(&grant.path).expect("file revision");
    let (tx, rx) = mpsc::channel();
    let t_view = Instant::now();
    let mut process = ViewProcess::spawn(tx, 1).expect("spawn view process");
    process
        .send(&Request::Open {
            path: grant.path.clone(),
            revision: revision.clone(),
            memory_mb: engine::job_budget(1).memory_mb,
            components: Vec::new(),
        })
        .expect("send open");
    match rx.recv().expect("open reply") {
        (_, Ok(Reply::Opened)) => {}
        other => panic!("unexpected open reply: {other:?}"),
    }
    let view_open_ack_ms = ms(t_view.elapsed());

    // 4. First preparation -> first exact tile.
    let slice = json!({"intent": "display"});
    let page_box = &sizes.pages[0];
    let scale = f64::from(VIEWPORT_W) / page_box.width_points;
    let page_px_h = (page_box.height_points * scale).round() as u32;
    let first_w = TILE_SIDE.min(VIEWPORT_W);
    let first_h = TILE_SIDE.min(VIEWPORT_H.min(page_px_h));
    let tile_matrix = |x_px: u32, y_px: u32| -> [f64; 6] {
        [
            scale,
            0.0,
            0.0,
            -scale,
            -f64::from(x_px),
            page_box.height_points * scale - f64::from(y_px),
        ]
    };

    let t_prep = Instant::now();
    process
        .send(&Request::Prepare {
            generation: 1,
            page: 1,
            slice: slice.clone(),
        })
        .expect("send prepare");
    match rx.recv().expect("prepare reply") {
        (_, Ok(Reply::Data { .. })) => {}
        other => panic!("unexpected prepare reply: {other:?}"),
    }
    process
        .send(&Request::Render {
            generation: 2,
            page: 1,
            matrix: tile_matrix(0, 0),
            width: first_w,
            height: first_h,
            opaque: true,
            preview: false,
            view: Some([0, 0, VIEWPORT_W as i32, VIEWPORT_H.min(page_px_h) as i32]),
            slice: slice.clone(),
        })
        .expect("send first tile");
    match rx.recv().expect("first tile reply") {
        (_, Ok(Reply::Tile(mut tile))) => {
            rgba_to_bgra(&mut tile.pixels);
        }
        other => panic!("unexpected first tile reply: {other:?}"),
    }
    let prepare_to_first_tile_ms = ms(t_prep.elapsed());

    // 5. First tile -> complete sharp viewport (remaining tiles covering VIEWPORT_W x VIEWPORT_H).
    let t_rest = Instant::now();
    let vis_h = VIEWPORT_H.min(page_px_h);
    let mut generation = 3u64;
    let mut y = 0u32;
    while y < vis_h {
        let h = TILE_SIDE.min(vis_h - y);
        let mut x = 0u32;
        while x < VIEWPORT_W {
            let w = TILE_SIDE.min(VIEWPORT_W - x);
            if x != 0 || y != 0 {
                process
                    .send(&Request::Render {
                        generation,
                        page: 1,
                        matrix: tile_matrix(x, y),
                        width: w,
                        height: h,
                        opaque: true,
                        preview: false,
                        view: None,
                        slice: slice.clone(),
                    })
                    .expect("send tile");
                match rx.recv().expect("tile reply") {
                    (_, Ok(Reply::Tile(mut tile))) => {
                        rgba_to_bgra(&mut tile.pixels);
                    }
                    other => panic!("unexpected tile reply: {other:?}"),
                }
                generation += 1;
            }
            x += TILE_SIDE;
        }
        y += TILE_SIDE;
    }
    let first_tile_to_viewport_ms = ms(t_rest.elapsed());
    let _ = process.kill();

    // End-to-end real `Opened::from_grant` + `prepare_first_page` spawn & time check.
    maybe_drop_file_cache(pdf);
    let spawns_before = engine::spawn_counter::snapshot();
    let readers = Readers::default();
    let t_full = Instant::now();
    let grant = Grant::acquire(pdf.to_path_buf()).expect("acquire grant for full open");
    let opened = Opened::from_grant(grant, None, readers, None).expect("Opened::from_grant");
    opened.prepare_first_page(&[]);
    let full_open_ms = ms(t_full.elapsed());
    let spawns = engine::spawn_counter::diff(spawns_before);
    drop(opened);

    Sample {
        entry_to_profile_ms,
        geometry_ms,
        catalog_ms,
        grant_to_meta_ms,
        view_open_ack_ms,
        prepare_to_first_tile_ms,
        first_tile_to_viewport_ms,
        full_open_ms,
        run_spawns: spawns.run,
        view_spawns: spawns.view,
        total_spawns: spawns.total(),
    }
}

#[test]
fn synthetic_pdf_builder_produces_valid_structure() {
    let dir = tempfile::tempdir().unwrap();
    for pages in PAGE_COUNTS {
        let path = dir.path().join(format!("synthetic-{pages}.pdf"));
        let bytes = write_synthetic_pdf(&path, pages).unwrap();
        assert!(bytes > 200, "pages={pages} bytes={bytes}");
        let raw = fs::read(&path).unwrap();
        assert!(raw.starts_with(b"%PDF-1.4\n"));
        assert!(raw.ends_with(b"%%EOF\n"));
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains(&format!("/Count {pages}")));
        assert!(text.contains("/PageLabels"));
        assert!(text.contains("/Outlines"));
        assert!(text.contains("/OpenAction"));
    }
}

#[test]
#[ignore = "needs evb-engine next to the test binary; run with --ignored --nocapture"]
fn bench_open_first_page() {
    let runs: usize = std::env::var("EVB_OPEN_BENCH_RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(5);
    let dir = tempfile::tempdir().unwrap();
    println!(
        "OPEN_BENCH_HEADER|pages|file_bytes|runs|p1_profile_med|p1_profile_max|p2_geo_med|p2_cat_med|p2_meta_med|p2_meta_max|p3_view_med|p3_view_max|p4_tile1_med|p4_tile1_max|p5_vp_med|p5_vp_max|full_open_med|full_open_max|run_spawns|view_spawns|total_spawns"
    );
    for pages in PAGE_COUNTS {
        let pdf = dir.path().join(format!("bench-{pages}.pdf"));
        let file_bytes = write_synthetic_pdf(&pdf, pages).unwrap();
        let mut samples = Vec::with_capacity(runs);
        for run in 0..runs {
            let profile = dir.path().join(format!("profile-{pages}-{run}"));
            fs::create_dir_all(&profile).unwrap();
            samples.push(measure_once(&pdf, &profile));
        }
        let stat = |f: fn(&Sample) -> f64| {
            let mut vals: Vec<f64> = samples.iter().map(f).collect();
            median_and_worst(&mut vals)
        };
        let (p1_m, p1_w) = stat(|s| s.entry_to_profile_ms);
        let (p2g_m, _) = stat(|s| s.geometry_ms);
        let (p2c_m, _) = stat(|s| s.catalog_ms);
        let (p2_m, p2_w) = stat(|s| s.grant_to_meta_ms);
        let (p3_m, p3_w) = stat(|s| s.view_open_ack_ms);
        let (p4_m, p4_w) = stat(|s| s.prepare_to_first_tile_ms);
        let (p5_m, p5_w) = stat(|s| s.first_tile_to_viewport_ms);
        let (full_m, full_w) = stat(|s| s.full_open_ms);
        let last = samples[samples.len() - 1];
        println!(
            "OPEN_BENCH_ROW|{pages}|{file_bytes}|{runs}|{p1_m:.2}|{p1_w:.2}|{p2g_m:.2}|{p2c_m:.2}|{p2_m:.2}|{p2_w:.2}|{p3_m:.2}|{p3_w:.2}|{p4_m:.2}|{p4_w:.2}|{p5_m:.2}|{p5_w:.2}|{full_m:.2}|{full_w:.2}|{}|{}|{}",
            last.run_spawns, last.view_spawns, last.total_spawns,
        );
    }
}
