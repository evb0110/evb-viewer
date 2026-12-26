//! Times one continuous zoom packet and one scroll packet across short and
//! long books (1, 200, 1,000, 2,000, 5,000, and 10,000 pages; equal and mixed
//! page sizes; single and facing view modes):
//! `cargo run --locked --release -p evb-desktop --bin zoom-layout-bench [rounds]`.

use std::hint::black_box;
use std::time::Instant;

use evb_desktop::layout::{Anchor, LayoutCache, PageBox, ViewMode};

const VIEWPORT: (f64, f64) = (1440.0, 900.0);
const SCALE_FACTOR: f32 = 2.0;
const PAGE_COUNTS: [usize; 6] = [1, 200, 1_000, 2_000, 5_000, 10_000];

#[derive(Clone, Copy)]
enum SizeKind {
    Equal,
    Mixed,
}

impl SizeKind {
    fn label(self) -> &'static str {
        match self {
            Self::Equal => "equal",
            Self::Mixed => "mixed",
        }
    }
}

fn mode_label(mode: ViewMode) -> &'static str {
    match mode {
        ViewMode::Single => "single",
        ViewMode::Facing => "facing",
        ViewMode::FacingFirstSingle => "facing-cover",
    }
}

fn make_pages(count: usize, kind: SizeKind) -> Vec<PageBox> {
    match kind {
        SizeKind::Equal => vec![
            PageBox {
                view_box: [0.0, 0.0, 612.0, 792.0],
                rotation: 0,
                user_unit: 1.0,
            };
            count
        ],
        SizeKind::Mixed => {
            let mut state = 0x9e37_79b9_7f4a_7c15_u64 ^ (count as u64);
            let mut next_u64 = || {
                state ^= state >> 12;
                state ^= state << 25;
                state ^= state >> 27;
                state.wrapping_mul(0x2545_f491_4f6c_dd1d)
            };
            let presets: [(f64, f64, u16); 6] = [
                (612.0, 792.0, 0),
                (595.0, 842.0, 0),
                (672.0, 1008.0, 0),
                (842.0, 1191.0, 0),
                (612.0, 792.0, 90),
                (500.0, 720.0, 270),
            ];
            (0..count)
                .map(|i| {
                    let r = next_u64();
                    let (w, h, rot) = presets[(i + (r as usize)) % presets.len()];
                    let jitter_w = ((r >> 16) & 0x1f) as f64 * 0.5;
                    let jitter_h = ((r >> 24) & 0x3f) as f64 * 0.5;
                    PageBox {
                        view_box: [0.0, 0.0, w + jitter_w, h + jitter_h],
                        rotation: rot,
                        user_unit: 1.0,
                    }
                })
                .collect()
        }
    }
}

struct Stats {
    min_us: f64,
    median_us: f64,
    p95_us: f64,
}

fn summarize(mut samples: Vec<f64>) -> Stats {
    samples.sort_by(f64::total_cmp);
    let len = samples.len();
    let min_us = samples[0];
    let median_us = samples[len / 2];
    let p95_us = samples[(len * 95) / 100];
    Stats {
        min_us,
        median_us,
        p95_us,
    }
}

fn bench_zoom_packet(pages: &[PageBox], mode: ViewMode, rounds: usize) -> Stats {
    let mut cache = LayoutCache::default();
    let mid_page = (pages.len() / 2).max(1);
    let mut scale = 1.25_f64;
    let mut geometry = cache.geometry(
        1,
        1,
        pages,
        0,
        false,
        mode,
        true,
        mid_page,
        scale,
        None,
        VIEWPORT,
        SCALE_FACTOR,
        0.0,
    );
    let mut scroll = geometry.scroll_for_anchor(&Anchor::page_start(mid_page), None);
    let focus = (VIEWPORT.0 * 0.58, VIEWPORT.1 * 0.42);
    let mut current_page = mid_page;

    let mut step_once = |i: usize| {
        let factor = if (i / 16).is_multiple_of(2) {
            1.03
        } else {
            1.0 / 1.03
        };
        let anchor = geometry.anchor_from_scroll(
            scroll,
            (
                focus.0 / geometry.viewport_width,
                focus.1 / geometry.viewport_height,
            ),
        );
        let base_scale = geometry.scale_for_page(anchor.page, scale);
        let next_scale = (base_scale * factor).clamp(0.25, 8.0);
        let next = cache.geometry(
            1,
            1,
            pages,
            0,
            false,
            mode,
            true,
            current_page,
            next_scale,
            None,
            VIEWPORT,
            SCALE_FACTOR,
            0.0,
        );
        scroll = geometry.zoomed(scroll, &next, focus);
        scroll = next.settled(scroll);
        let vis = next.visibility(scroll, 0.0);
        current_page = next.page_indicator(scroll, current_page);
        let mut rect_sum = 0.0_f64;
        if let Some((first, last)) = vis.range {
            for index in (first - 1)..last {
                let r = next.page_rect(index).unwrap();
                rect_sum += r.left + r.top + r.width + r.height;
            }
        }
        black_box((scroll, vis, current_page, rect_sum));
        scale = next_scale;
        geometry = next;
    };

    for i in 0..8 {
        step_once(i);
    }
    let mut samples = Vec::with_capacity(rounds);
    for i in 0..rounds {
        let start = Instant::now();
        step_once(i);
        samples.push(start.elapsed().as_secs_f64() * 1_000_000.0);
    }
    summarize(samples)
}

fn bench_scroll_packet(pages: &[PageBox], mode: ViewMode, rounds: usize) -> Stats {
    let mut cache = LayoutCache::default();
    let mid_page = (pages.len() / 2).max(1);
    let scale = 1.5_f64;
    let geometry = cache.geometry(
        1,
        1,
        pages,
        0,
        false,
        mode,
        true,
        mid_page,
        scale,
        None,
        VIEWPORT,
        SCALE_FACTOR,
        0.0,
    );
    let mut scroll = geometry.scroll_for_anchor(&Anchor::page_start(mid_page), None);
    let mut current_page = mid_page;

    let mut step_once = |i: usize| {
        let dy = if (i / 16).is_multiple_of(2) {
            48.0
        } else {
            -48.0
        };
        let geom = cache.geometry(
            1,
            1,
            pages,
            0,
            false,
            mode,
            true,
            current_page,
            scale,
            None,
            VIEWPORT,
            SCALE_FACTOR,
            0.0,
        );
        scroll = geom.scrolled(scroll, 0.0, dy);
        let vis = geom.visibility(scroll, 0.0);
        current_page = geom.page_indicator(scroll, current_page);
        let mut rect_sum = 0.0_f64;
        if let Some((first, last)) = vis.range {
            for index in (first - 1)..last {
                let r = geom.page_rect(index).unwrap();
                rect_sum += r.left + r.top + r.width + r.height;
            }
        }
        black_box((scroll, vis, current_page, rect_sum));
    };

    for i in 0..8 {
        step_once(i);
    }
    let mut samples = Vec::with_capacity(rounds);
    for i in 0..rounds {
        let start = Instant::now();
        step_once(i);
        samples.push(start.elapsed().as_secs_f64() * 1_000_000.0);
    }
    summarize(samples)
}

fn main() {
    let rounds: usize = std::env::args()
        .nth(1)
        .and_then(|arg| arg.parse().ok())
        .unwrap_or(120);
    println!(
        "zoom_layout_bench os={} arch={} rounds={rounds}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    println!(
        "{:<22} {:>10} {:>10} {:>10} | {:>10} {:>10} {:>10}",
        "case", "zoom min", "zoom med", "zoom p95", "scr min", "scr med", "scr p95"
    );
    println!("{}", "-".repeat(90));
    for &count in &PAGE_COUNTS {
        for kind in [SizeKind::Equal, SizeKind::Mixed] {
            let pages = make_pages(count, kind);
            for mode in [ViewMode::Single, ViewMode::Facing] {
                let zoom = bench_zoom_packet(&pages, mode, rounds);
                let scroll = bench_scroll_packet(&pages, mode, rounds);
                let label = format!("{count}p {} {}", kind.label(), mode_label(mode));
                println!(
                    "{label:<22} {:>7.2} us {:>7.2} us {:>7.2} us | {:>7.2} us {:>7.2} us {:>7.2} us",
                    zoom.min_us,
                    zoom.median_us,
                    zoom.p95_us,
                    scroll.min_us,
                    scroll.median_us,
                    scroll.p95_us
                );
            }
        }
    }
}
