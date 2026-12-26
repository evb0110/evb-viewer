//! A single page cannot distinguish large print from a fine scan. Keep the
//! release estimate unless several kept pages agree on ordinary book leading
//! at 600 dpi. Never use an individual page's type to lower its resolution.
use scan_primitives::GrayImage;

const MIN_AGREEMENT: usize = 3;

/// At 600 dpi a 210 mm long edge is already a small book. Requiring both
/// leaf size and line spacing keeps A4 at 400 dpi and large print at 300 dpi
/// out of the evidence. A spread contributes one observation, not two.
pub fn fine_scan_candidate(width_pt: f64, height_pt: f64) -> bool {
    let leaf = if width_pt > height_pt * 1.15 {
        (width_pt / 2.).max(height_pt)
    } else {
        width_pt.max(height_pt)
    };
    leaf * 25.4 >= 210. * 600.
}

/// Measure the already decoded detection image. Sample across each row,
/// counting separate dark runs so that solid rules and plates don't vote.
/// Look for repeated text bands with roughly 11–17 pt baseline spacing at
/// 600 dpi. A 400 dpi body page usually has substantially tighter spacing.
pub fn fine_scan_evidence(image: &GrayImage, render_dpi: f64, source_dpi: f64) -> Option<bool> {
    if (source_dpi - 72.).abs() > 0.5 {
        return None;
    }
    let scale = 72. / render_dpi;
    if !fine_scan_candidate(image.width() as f64 * scale, image.height() as f64 * scale) {
        return Some(false);
    }
    let step = (image.width() / 512).max(1);
    let mut start = None;
    let mut last = None;
    let mut pitches = 0;
    let mut fine = 0;
    for y in 0..image.height() {
        let mut ink = false;
        let mut runs = 0;
        for &pixel in image.row(y).iter().step_by(step) {
            let dark = pixel < 160;
            runs += usize::from(dark && !ink);
            ink = dark;
        }
        if runs >= 16 {
            start.get_or_insert(y);
        } else if let Some(top) = start.take() {
            let height = (y - top) as f64 * scale;
            if !(24.0..=85.0).contains(&height) {
                continue;
            }
            if let Some(previous) = last {
                let pitch = (top - previous) as f64 * scale;
                pitches += 1;
                fine += usize::from((92.0..=142.0).contains(&pitch));
            }
            last = Some(top);
        }
    }
    Some(fine >= 8 && fine * 3 >= pitches * 2)
}

/// Count each kept candidate once, across all detection windows.
#[derive(Default)]
pub struct BookResolution {
    eligible: usize,
    fine: usize,
}

impl BookResolution {
    pub fn observe(&mut self, fine: bool) {
        self.eligible += 1;
        self.fine += usize::from(fine);
    }

    pub fn scan_dpi(&self, source_dpi: f64, width_pt: f64, height_pt: f64) -> Option<f64> {
        let release =
            crate::placeholder_scan_dpi(source_dpi, width_pt.max(height_pt) * 25.4 / 72.)?;
        if self.fine >= MIN_AGREEMENT
            && self.fine * 2 > self.eligible
            && fine_scan_candidate(width_pt, height_pt)
        {
            Some(600.)
        } else {
            Some(release)
        }
    }
}
