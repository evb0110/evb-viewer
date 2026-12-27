use super::*;

fn syriac(w: &Word) -> bool {
    w.text
        .chars()
        .any(|c| Script::of(c) == Some(Script::Syriac))
}

fn height(l: &Line) -> f64 {
    l.letter_height.unwrap_or(l.bbox[3] - l.bbox[1])
}

fn body(l: &Line) -> bool {
    l.direction == Direction::Rtl
        && l.text_angle.unwrap_or_default() == 0.
        && height(l) >= 28.
        && l.words
            .iter()
            .filter(|w| w.confidence >= 75. && syriac(w))
            .count()
            >= 3
}

pub fn needs_reread(page: &Page) -> bool {
    if page.width * page.height > 20_000_000. {
        return false;
    }
    let lines: Vec<_> = page.lines().filter(|l| body(l)).collect();
    lines.len() >= 2
        && lines
            .iter()
            .any(|l| l.words.iter().any(|w| w.confidence < 75.))
}

pub fn crop(page: &Page) -> Option<Rect> {
    let lines: Vec<_> = page.lines().filter(|l| body(l)).collect();
    if lines.len() < 2 {
        return None;
    }
    let [l, t, r, b] = lines.iter().map(|l| l.bbox).reduce(union)?;
    let pad = (1.5 * median(lines.into_iter().map(height).collect()))
        .round()
        .max(32.);
    let rect = [
        (l.floor() - pad).max(0.),
        (t.floor() - pad).max(0.),
        (r.ceil() + pad).min(page.width),
        (b.ceil() + pad).min(page.height),
    ];
    (area(rect) > 0. && area(rect) < page.width * page.height * 0.85).then_some(rect)
}

#[derive(Debug, Deserialize)]
pub struct Region {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

impl From<Rect> for Region {
    fn from([left, top, r, b]: Rect) -> Self {
        Self {
            left,
            top,
            width: r - left,
            height: b - top,
        }
    }
}

fn aligned(a: Rect, b: Rect) -> bool {
    let d = (a[3] - a[1])
        .min(b[3] - b[1])
        .min(a[2] - a[0])
        .min(b[2] - b[0])
        / 3.;
    (a[0] - b[0]).abs() <= d
        && (a[2] - b[2]).abs() <= d
        && (a[1] + a[3] - b[1] - b[3]).abs() <= 2. * d
}

/// Replace only a unique aligned improvement. The full-resolution pass
/// retains its line geometry and word order, including neighboring Latin runs.
pub fn apply(page: &mut Page, alternate: &Page, region: Option<Region>) {
    if alternate.width <= 0. || alternate.height <= 0. {
        return;
    }
    let Region {
        left,
        top,
        width,
        height,
    } = region.unwrap_or(Region {
        left: 0.,
        top: 0.,
        width: page.width,
        height: page.height,
    });
    let (sx, sy) = (width / alternate.width, height / alternate.height);
    let candidates: Vec<_> = alternate
        .words()
        .filter(|w| w.confidence >= 75. && syriac(w))
        .map(|w| {
            let [x, y, r, b] = w.bbox;
            (
                [left + x * sx, top + y * sy, left + r * sx, top + b * sy],
                w,
            )
        })
        .collect();
    for l in page
        .blocks
        .iter_mut()
        .flat_map(|b| &mut b.paragraphs)
        .flat_map(|p| &mut p.lines)
        .filter(|l| body(l))
    {
        let original = &l.words;
        l.words = original
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let weak = w.confidence < 75.
                    && w.text.chars().count() >= 2
                    && w.text.chars().all(|c| c.script() == UnicodeScriptId::Latin)
                    && [i.wrapping_sub(1), i + 1].iter().all(|&j| {
                        original
                            .get(j)
                            .is_none_or(|w| w.direction != Direction::Ltr)
                    });
                if w.confidence < 85. && (weak || syriac(w)) {
                    let mut matches = candidates.iter().filter(|(b, _)| {
                        b[1] < l.bbox[3] && b[3] > l.bbox[1] && aligned(w.bbox, *b)
                    });
                    if let Some((_, other)) = matches.next() {
                        if matches.next().is_none()
                            && other.confidence >= w.confidence + if weak { 5. } else { 10. }
                        {
                            return Word {
                                cuts: None,
                                bbox: w.bbox,
                                ..(*other).clone()
                            };
                        }
                    }
                }
                w.clone()
            })
            .collect();
    }
}
