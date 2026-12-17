//! Keep facing halves together when snapping the scanner's vertical jitter.
use crate::{
    policy::{override_for, physical},
    source::Sheet,
};
use serde_json::{json, Value as V};

#[derive(Clone, Copy)]
struct Cluster {
    lo: f64,
    hi: f64,
    center: f64,
    size: usize,
}
fn clusters(mut samples: Vec<f64>, tolerance: f64) -> Vec<Cluster> {
    samples.sort_by(f64::total_cmp);
    let mut result = Vec::new();
    let mut pending = vec![samples.as_slice()];
    while let Some(run) = pending.pop() {
        if run.is_empty() {
            continue;
        }
        let (mut left, mut best) = (0, &run[..1]);
        for right in 0..run.len() {
            while run[right] - run[left] > tolerance {
                left += 1;
            }
            let candidate = &run[left..=right];
            if candidate.len() > best.len()
                || candidate.len() == best.len()
                    && candidate[candidate.len() - 1] - candidate[0]
                        < best[best.len() - 1] - best[0]
            {
                best = candidate;
            }
        }
        let lo = best[0];
        let hi = best[best.len() - 1];
        result.push(Cluster {
            lo,
            hi,
            center: best[(best.len() - 1) / 2],
            size: best.len(),
        });
        pending.push(&run[..run.partition_point(|x| *x < lo)]);
        pending.push(&run[run.partition_point(|x| *x <= hi)..]);
    }
    result.sort_by(|a, b| a.lo.total_cmp(&b.lo));
    result
}

pub fn apply(records: &mut [V], sheets: &[Sheet], settings: &V) {
    let height = sheets
        .iter()
        .map(|s| physical(&s.view).1)
        .fold(0., f64::max);
    if height <= 0. {
        return;
    }
    let tolerance = 4. * 72. / 25.4 / height;
    let mut all = vec![];
    let mut tops = Vec::new();
    for (index, r) in records.iter().enumerate() {
        let p = override_for(settings, index + 1);
        let mut sheet = vec![];
        if p["excluded"] != true {
            for half in ["full", "left", "right"] {
                let placement = p["placementOverrides"][half]
                    .as_str()
                    .or(settings["pageAlignment"].as_str());
                if placement != Some("ink") {
                    continue;
                }
                let measured = &r["pagePlanEvidence"]["outputs"][half]["contentBox"];
                if let Some(y) = p["manualContentBoxes"][half]["yNormalized"]
                    .as_f64()
                    .or(measured["yNormalized"].as_f64())
                {
                    let y = y * physical(&sheets[index].view).1 / height;
                    all.push(y);
                    sheet.push((half, y));
                }
            }
        }
        tops.push(sheet);
    }
    if all.is_empty() {
        return;
    }
    let n = all.len().min(256);
    let samples = (0..n)
        .map(|i| all[i * (all.len() - 1) / (n - 1).max(1)])
        .collect();
    let clusters = clusters(samples, tolerance);
    let threshold = n.div_ceil(20).max(2);
    let edge = clusters
        .iter()
        .find(|c| c.size >= threshold)
        .unwrap_or(&clusters[0])
        .center;
    for (r, top) in records.iter_mut().zip(tops) {
        if !r["placementAnchors"].is_null() {
            continue;
        }
        let (mut support, mut correction, mut bottom) = (0, 0_f64, 0_f64);
        for &(_, y) in &top {
            bottom = bottom.max(y);
            let distance = |c: &&Cluster| (c.lo - y).max(y - c.hi);
            let nearest = clusters
                .iter()
                .filter(|c| c.hi.max(y) - c.lo.min(y) <= tolerance)
                .min_by(|a, b| distance(a).total_cmp(&distance(b)));
            let (size, shift) = nearest.map_or((1, 0.), |c| (c.size, c.center - y));
            if size > support || size == support && shift.abs() < correction.abs() {
                support = size;
                correction = shift;
            }
        }
        for (half, y) in top {
            r["placementAnchors"][half] =
                json!({"yNormalized":(y+correction.min(edge+1.-bottom)-edge).clamp(0.,1.)});
        }
    }
}
