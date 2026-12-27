use super::*;

#[derive(Clone, Copy)]
pub(super) struct Axis(f64, f64);
#[derive(Clone, Copy)]
pub(super) struct Extent {
    pub start: f64,
    pub end: f64,
    near: f64,
    far: f64,
}

fn shares(a: f64, b: f64, c: f64, d: f64) -> bool {
    let min = (b - a).min(d - c);
    if min > 0. {
        2. * (b.min(d) - a.max(c)) > min
    } else {
        a < d && c < b
    }
}

impl Extent {
    pub fn shares(self, b: Self) -> bool {
        shares(self.start, self.end, b.start, b.end)
    }

    fn before(self, b: Self, dir: Direction) -> bool {
        if self.shares(b) {
            self.near < b.near
        } else if dir == Direction::Rtl {
            self.end > b.end
        } else {
            self.start < b.start
        }
    }
}

impl Axis {
    fn new(l: &Line) -> Self {
        if let Some(deg) = l.text_angle {
            let (s, c) = deg.to_radians().sin_cos();
            Self((c * 1e9).round() / 1e9, (-s * 1e9).round() / 1e9)
        } else {
            let k = l.baseline.map_or(0., |b| b.slope);
            let n = k.hypot(1.);
            Self(1. / n, k / n)
        }
    }

    pub fn vertical(self) -> bool {
        self.1.abs() > self.0.abs()
    }

    pub fn horizontal(self) -> bool {
        self.0 >= 0.99
    }

    fn column(self) -> Self {
        if self.vertical() {
            Self(0., self.1.signum())
        } else {
            Self(self.0.signum(), 0.)
        }
    }

    pub fn measure(self, [l, t, r, b]: Rect) -> Extent {
        let Self(x, y) = self;
        Extent {
            start: (l * x).min(r * x) + (t * y).min(b * y),
            end: (l * x).max(r * x) + (t * y).max(b * y),
            near: (-l * y).min(-r * y) + (t * x).min(b * x),
            far: (-l * y).max(-r * y) + (t * x).max(b * x),
        }
    }
}

pub(super) struct WorkLine<'a> {
    pub source: &'a Line,
    pub anchor: usize,
    pub axis: Axis,
    bbox: Rect,
    pub pieces: Vec<Piece>,
    pub spans: Vec<Span>,
    pub syr: Option<usize>,
}

impl<'a> WorkLine<'a> {
    fn new(source: &'a Line, anchor: usize, bbox: Rect, pieces: Vec<Piece>) -> Self {
        Self {
            source,
            anchor,
            bbox,
            pieces,
            axis: Axis::new(source),
            spans: vec![],
            syr: None,
        }
    }
}

pub(super) struct WorkParagraph<'a> {
    pub source: &'a Paragraph,
    pub anchor: usize,
    bbox: Rect,
    pub lines: Vec<WorkLine<'a>>,
}

pub(super) struct WorkBlock<'a> {
    bbox: Rect,
    pub paragraphs: Vec<WorkParagraph<'a>>,
}

/// Keep original token adjacency even when a different reader supplies one part.
fn split(w: &Word, pass: usize, axis: Axis, passes: &[Reading], order: &mut usize) -> Vec<Piece> {
    let mut runs: Vec<(Option<usize>, String)> = vec![];
    for c in w.text.chars() {
        let id = owner(passes, c);
        if let Some((last, text)) = runs
            .last_mut()
            .filter(|(o, _)| id.is_none() || o.is_none() || *o == id)
        {
            *last = last.or(id);
            text.push(c)
        } else {
            runs.push((id, c.into()))
        }
    }
    let d = usize::from(axis.vertical());
    let low = w.bbox[d];
    let high = w.bbox[d + 2];
    let forward = (if d == 1 { axis.1 } else { axis.0 } > 0.) != (w.direction == Direction::Rtl);
    let total = spacing(&w.text).max(1) as f64;
    let mut pos = 0;
    let at = |i: usize| ((high - low) * i as f64 / total).round();
    let boxes: Vec<_> = runs
        .iter()
        .map(|(_, s)| {
            let mut b = w.bbox;
            let from = at(pos);
            pos += spacing(s);
            let to = at(pos);
            if runs.len() > 1 {
                b[d] = if forward { low + from } else { high - to };
                b[d + 2] = if forward { low + to } else { high - from }
            }
            b
        })
        .collect();
    runs.into_iter()
        .enumerate()
        .map(|(i, (id, text))| {
            *order += 1;
            let bbox = boxes[i];
            Piece {
                pass,
                owner: id,
                order: *order,
                word: Word {
                    cuts: if boxes.len() == 1 && w.text == text {
                        w.cuts.clone()
                    } else {
                        None
                    },
                    bbox,
                    text,
                    confidence: w.confidence,
                    direction: w.direction,
                    lang: w.lang.clone(),
                },
                prev: boxes.get(i.wrapping_sub(1)).copied(),
                next: boxes.get(i + 1).copied(),
                extent: axis.measure(bbox),
            }
        })
        .collect()
}

#[derive(Clone, Copy)]
struct TargetEntry {
    lo: f64,
    hi: f64,
    ord: usize,
    loc: (usize, usize, usize),
    axis: Axis,
    l_extent: Extent,
    col_extent: Extent,
}

struct IntervalBand {
    entries: Vec<TargetEntry>,
    prefix_max_hi: Vec<f64>,
}

impl IntervalBand {
    fn new(mut entries: Vec<TargetEntry>) -> Self {
        entries.sort_by(|a, b| a.lo.total_cmp(&b.lo));
        let mut prefix_max_hi = Vec::with_capacity(entries.len());
        let mut running = f64::NEG_INFINITY;
        for entry in &entries {
            running = running.max(entry.hi);
            prefix_max_hi.push(running);
        }
        Self {
            entries,
            prefix_max_hi,
        }
    }

    fn query(&self, q_lo: f64, q_hi: f64, mut visit: impl FnMut(&TargetEntry)) {
        if self.entries.is_empty() {
            return;
        }
        if !q_lo.is_finite() || !q_hi.is_finite() {
            for entry in &self.entries {
                visit(entry);
            }
            return;
        }
        let end = self.entries.partition_point(|entry| entry.lo <= q_hi);
        let mut i = end;
        while i > 0 {
            i -= 1;
            if self.prefix_max_hi[i] < q_lo {
                break;
            }
            let entry = &self.entries[i];
            if entry.hi >= q_lo {
                visit(entry);
            }
        }
    }
}

/// Spatial index over all lines in `blocks` for one secondary fusion pass.
///
/// Each line is projected onto its conservative cross-axis coordinate interval
/// over the secondary pass's bounding box `[px_min, px_max] x [py_min, py_max]`.
/// Because `blocks` structure is invariant during word placement within a pass,
/// building this once reduces target lookup from `O(W * L)` to `O(W log L)`
/// while preserving exact `target()` matching and tie-breaking.
struct TargetIndex {
    horiz: IntervalBand,
    vert: IntervalBand,
    fallback: Vec<TargetEntry>,
}

impl TargetIndex {
    fn build(blocks: &[WorkBlock<'_>], page: &Page) -> Self {
        let mut px_min = f64::INFINITY;
        let mut px_max = f64::NEG_INFINITY;
        let mut py_min = f64::INFINITY;
        let mut py_max = f64::NEG_INFINITY;
        for b in &page.blocks {
            for p in &b.paragraphs {
                for l in &p.lines {
                    for w in &l.words {
                        let [wl, wt, wr, wb] = w.bbox;
                        px_min = px_min.min(wl).min(wr);
                        px_max = px_max.max(wl).max(wr);
                        py_min = py_min.min(wt).min(wb);
                        py_max = py_max.max(wt).max(wb);
                    }
                }
            }
        }
        let page_x_finite = px_min.is_finite() && px_max.is_finite();
        let page_y_finite = py_min.is_finite() && py_max.is_finite();

        let mut horiz = Vec::new();
        let mut vert = Vec::new();
        let mut fallback = Vec::new();
        let mut ord = 0usize;

        for (bi, b) in blocks.iter().enumerate() {
            for (pi, p) in b.paragraphs.iter().enumerate() {
                for (li, line) in p.lines.iter().enumerate() {
                    let axis = line.axis;
                    let l_extent = axis.measure(line.bbox);
                    let col_extent = axis.measure(b.bbox);
                    let loc = (bi, pi, li);
                    let cur_ord = ord;
                    ord += 1;

                    let Axis(ax, ay) = axis;
                    let (band_is_vert, bounds) = if axis.vertical() {
                        let d = -ay;
                        let bounds = if page_y_finite && d != 0.0 {
                            let c_min = (py_min * ax).min(py_max * ax);
                            let c_max = (py_min * ax).max(py_max * ax);
                            let a = (l_extent.near - c_max) / d;
                            let b = (l_extent.far - c_min) / d;
                            let lo = a.min(b);
                            let hi = a.max(b);
                            if lo.is_finite() && hi.is_finite() {
                                let eps = (lo.abs().max(hi.abs()) + 1.0) * 1e-9;
                                Some((lo - eps, hi + eps))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        (true, bounds)
                    } else {
                        let d = ax;
                        let bounds = if page_x_finite && d != 0.0 {
                            let c_min = (-px_min * ay).min(-px_max * ay);
                            let c_max = (-px_min * ay).max(-px_max * ay);
                            let a = (l_extent.near - c_max) / d;
                            let b = (l_extent.far - c_min) / d;
                            let lo = a.min(b);
                            let hi = a.max(b);
                            if lo.is_finite() && hi.is_finite() {
                                let eps = (lo.abs().max(hi.abs()) + 1.0) * 1e-9;
                                Some((lo - eps, hi + eps))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        (false, bounds)
                    };

                    match bounds {
                        Some((lo, hi)) => {
                            let entry = TargetEntry {
                                lo,
                                hi,
                                ord: cur_ord,
                                loc,
                                axis,
                                l_extent,
                                col_extent,
                            };
                            if band_is_vert {
                                vert.push(entry);
                            } else {
                                horiz.push(entry);
                            }
                        }
                        None => fallback.push(TargetEntry {
                            lo: f64::NEG_INFINITY,
                            hi: f64::INFINITY,
                            ord: cur_ord,
                            loc,
                            axis,
                            l_extent,
                            col_extent,
                        }),
                    }
                }
            }
        }

        Self {
            horiz: IntervalBand::new(horiz),
            vert: IntervalBand::new(vert),
            fallback,
        }
    }

    fn find(&self, bbox: Rect) -> Option<(usize, usize, usize)> {
        let mut best: Option<(usize, usize, usize)> = None;
        let mut best_ord = usize::MAX;
        let mut gap = f64::INFINITY;
        let mut overlap = 0.;

        let mut consider = |entry: &TargetEntry| {
            let w = entry.axis.measure(bbox);
            let l = entry.l_extent;
            if !shares(w.near, w.far, l.near, l.far) {
                return;
            }
            let cx = (w.start + w.end) * 0.5;
            let dist = (l.start - cx).max(cx - l.end).max(0.);
            if dist > 0. {
                let col = entry.col_extent;
                if cx < col.start || cx > col.end {
                    return;
                }
            }
            let cover = l.far.min(w.far) - l.near.max(w.near);
            let better = dist < gap
                || (dist == gap && (cover > overlap || (cover == overlap && entry.ord < best_ord)));
            if better {
                gap = dist;
                overlap = cover;
                best_ord = entry.ord;
                best = Some(entry.loc);
            }
        };

        let [wl, wt, wr, wb] = bbox;
        if !self.horiz.entries.is_empty() {
            self.horiz.query(wt.min(wb), wt.max(wb), &mut consider);
        }
        if !self.vert.entries.is_empty() {
            self.vert.query(wl.min(wr), wl.max(wr), &mut consider);
        }
        for entry in &self.fallback {
            consider(entry);
        }
        best
    }
}

fn columns(mut pieces: Vec<Piece>, axis: Axis, blocks: &[WorkBlock]) -> Vec<Vec<Piece>> {
    let axis = axis.column();
    let cols: Vec<_> = blocks.iter().map(|b| axis.measure(b.bbox)).collect();
    let mut gutters = vec![];
    for (i, a) in cols.iter().enumerate() {
        for (j, b) in cols.iter().enumerate().skip(i + 1) {
            if a.far.min(b.far) > a.near.max(b.near) && (a.end <= b.start || b.end <= a.start) {
                gutters.push((i, j))
            }
        }
    }
    // A gutter separates text only beside text. A word on a row of its own,
    // such as part of a heading over both columns, may cover it.
    let rows: Vec<_> = blocks
        .iter()
        .flat_map(|b| &b.paragraphs)
        .flat_map(|p| &p.lines)
        .map(|l| axis.measure(l.bbox))
        .collect();
    let spanning = pieces.iter().filter(|p| p.owned()).any(|p| {
        let e = axis.measure(p.word.bbox);
        gutters.iter().any(|&(i, j)| {
            e.start < cols[i].end.min(cols[j].end) && e.end > cols[i].start.max(cols[j].start)
        }) && !rows.iter().any(|r| shares(r.near, r.far, e.near, e.far))
    });
    if gutters.is_empty() || spanning {
        return vec![pieces];
    }
    pieces.sort_by(|a, b| {
        let x = axis.measure(a.word.bbox);
        let y = axis.measure(b.word.bbox);
        x.start.total_cmp(&y.start).then(x.end.total_cmp(&y.end))
    });
    let mut parts = vec![];
    let mut part = vec![];
    let mut prev = vec![false; cols.len()];
    for p in pieces {
        let e = axis.measure(p.word.bbox);
        let here: Vec<_> = cols.iter().map(|&c| c.shares(e)).collect();
        if gutters.iter().any(|&(i, j)| here[i] && here[j]) {
            continue;
        }
        if gutters
            .iter()
            .any(|&(i, j)| prev[i] && here[j] || prev[j] && here[i])
        {
            parts.push(std::mem::take(&mut part))
        }
        part.push(p);
        if here.contains(&true) {
            prev = here
        }
    }
    if !part.is_empty() {
        parts.push(part)
    }
    parts
}

fn insert<'a>(
    blocks: &mut Vec<WorkBlock<'a>>,
    lines: Vec<(&'a Paragraph, WorkLine<'a>)>,
    dir: Direction,
) {
    let mut created: Vec<WorkBlock> = vec![];
    for (source, line) in lines {
        let bbox = line.bbox;
        let axis = line.axis.column();
        let x = (bbox[0] + bbox[2]) * 0.5;
        let y = (bbox[1] + bbox[3]) * 0.5;
        let contains = |b: Rect| b[0] <= x && x <= b[2] && b[1] <= y && y <= b[3];
        let pos = |b: Rect| axis.measure(b).near;
        if let Some((block, p)) = blocks.iter_mut().find_map(|b| {
            b.paragraphs
                .iter_mut()
                .find(|p| contains(p.bbox))
                .map(|p| (&mut b.bbox, p))
        }) {
            let i = p
                .lines
                .iter()
                .position(|l| pos(l.bbox) > pos(bbox))
                .unwrap_or(p.lines.len());
            p.lines.insert(i, line);
            p.bbox = union(p.bbox, bbox);
            *block = union(*block, bbox);
            continue;
        }
        let holder = if let Some(b) = blocks.iter_mut().find(|b| contains(b.bbox)) {
            b
        } else {
            let i = created
                .iter()
                .position(|b| axis.measure(b.bbox).shares(axis.measure(bbox)))
                .unwrap_or_else(|| {
                    created.push(WorkBlock {
                        bbox,
                        paragraphs: vec![],
                    });
                    created.len() - 1
                });
            &mut created[i]
        };
        let paras = &mut holder.paragraphs;
        let i = paras
            .iter()
            .position(|p| std::ptr::eq(p.source, source))
            .unwrap_or_else(|| {
                let i = paras
                    .iter()
                    .position(|p| pos(p.bbox) > pos(bbox))
                    .unwrap_or(paras.len());
                paras.insert(
                    i,
                    WorkParagraph {
                        source,
                        anchor: line.anchor,
                        bbox,
                        lines: vec![],
                    },
                );
                i
            });
        paras[i].lines.push(line);
        paras[i].bbox = union(paras[i].bbox, bbox);
        holder.bbox = union(holder.bbox, bbox);
    }
    for b in created {
        let axis = b.paragraphs[0].lines[0].axis.column();
        let e = axis.measure(b.bbox);
        let meets = |o: &WorkBlock| {
            let o = axis.measure(o.bbox);
            e.start < o.end && o.start < e.end
        };
        // Text over several columns comes before all of them, not between two.
        let wide = blocks.iter().filter(|o| meets(o)).count() > 1;
        let i = blocks
            .iter()
            .position(|other| {
                let o = axis.measure(other.bbox);
                if wide {
                    meets(other) && e.near < o.near
                } else {
                    e.before(o, dir)
                }
            })
            .unwrap_or(blocks.len());
        blocks.insert(i, b)
    }
}

fn target_linear(blocks: &[WorkBlock<'_>], bbox: Rect) -> Option<(usize, usize, usize)> {
    let mut best = None;
    let mut gap = f64::INFINITY;
    let mut overlap = 0.;
    for (bi, b) in blocks.iter().enumerate() {
        for (pi, p) in b.paragraphs.iter().enumerate() {
            for (li, line) in p.lines.iter().enumerate() {
                let w = line.axis.measure(bbox);
                let l = line.axis.measure(line.bbox);
                if !shares(w.near, w.far, l.near, l.far) {
                    continue;
                }
                let cx = (w.start + w.end) * 0.5;
                let dist = (l.start - cx).max(cx - l.end).max(0.);
                if dist > 0. {
                    let col = line.axis.measure(b.bbox);
                    if cx < col.start || cx > col.end {
                        continue;
                    }
                }
                let cover = l.far.min(w.far) - l.near.max(w.near);
                if dist < gap || dist == gap && cover > overlap {
                    gap = dist;
                    overlap = cover;
                    best = Some((bi, pi, li));
                }
            }
        }
    }
    best
}

enum TargetLookup {
    None,
    Linear,
    Indexed(TargetIndex),
}

impl TargetLookup {
    fn for_pass(pass: usize, blocks: &[WorkBlock<'_>], page: &Page) -> Self {
        if pass == 0 || blocks.is_empty() {
            return Self::None;
        }
        let mut words = 0usize;
        for b in &page.blocks {
            for p in &b.paragraphs {
                for l in &p.lines {
                    words = words.saturating_add(l.words.len());
                    if words >= 2 {
                        return Self::Indexed(TargetIndex::build(blocks, page));
                    }
                }
            }
        }
        if words == 1 {
            Self::Linear
        } else {
            Self::None
        }
    }

    fn find(&self, blocks: &[WorkBlock<'_>], bbox: Rect) -> Option<(usize, usize, usize)> {
        match self {
            Self::None => None,
            Self::Linear => target_linear(blocks, bbox),
            Self::Indexed(idx) => idx.find(bbox),
        }
    }
}

pub(super) fn place<'a>(active: &[(usize, &'a Page)], passes: &[Reading]) -> Vec<WorkBlock<'a>> {
    let mut blocks = vec![];
    for &(pass, page) in active {
        let mut order = 0;
        let mut missed = vec![];
        let lookup = TargetLookup::for_pass(pass, &blocks, page);
        for b in &page.blocks {
            let mut lines = vec![];
            let mut paragraphs = vec![];
            for p in &b.paragraphs {
                let mut primary = vec![];
                for l in &p.lines {
                    let axis = Axis::new(l);
                    let mut left = vec![];

                    for w in &l.words {
                        let pieces = split(w, pass, axis, passes, &mut order);
                        if let Some((bi, pi, li)) = lookup.find(&blocks, w.bbox) {
                            blocks[bi].paragraphs[pi].lines[li].pieces.extend(pieces);
                            continue;
                        }
                        left.extend(pieces)
                    }
                    if pass == 0 {
                        primary.push(WorkLine::new(l, pass, l.bbox, left));
                        continue;
                    }
                    if left.is_empty() {
                        continue;
                    }
                    for mut part in columns(left, axis, &blocks) {
                        let len = part.len();
                        part.retain(Piece::allowed);
                        if len != part.len() && !part.iter().any(|p| p.owned()) {
                            continue;
                        }
                        if let Some(bbox) = part.iter().map(|p| p.word.bbox).reduce(union) {
                            lines.push((p, WorkLine::new(l, pass, bbox, part)))
                        }
                    }
                }
                if pass == 0 {
                    paragraphs.push(WorkParagraph {
                        source: p,
                        anchor: 0,
                        bbox: p.bbox,
                        lines: primary,
                    })
                }
            }
            if pass == 0 {
                blocks.push(WorkBlock {
                    bbox: b.bbox,
                    paragraphs,
                })
            } else if !lines.is_empty() {
                missed.push(lines)
            }
        }
        for lines in missed {
            insert(&mut blocks, lines, passes[0].direction())
        }
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_word(bbox: Rect) -> Word {
        Word {
            cuts: None,
            text: "w".into(),
            bbox,
            confidence: 90.0,
            direction: Direction::Ltr,
            lang: Some("eng".into()),
        }
    }

    fn make_line(
        bbox: Rect,
        slope: Option<f64>,
        text_angle: Option<f64>,
        words: Vec<Word>,
    ) -> Line {
        Line {
            kind: "text".into(),
            bbox,
            direction: Direction::Ltr,
            lang: Some("eng".into()),
            baseline: slope.map(|slope| Baseline {
                slope,
                intercept: 0.0,
            }),
            text_angle,
            letter_height: Some(14.0),
            words,
        }
    }

    #[test]
    fn target_index_matches_linear_scan_across_orientations_and_ties() {
        let primary_lines = vec![
            // Horizontal
            make_line([100., 100., 800., 124.], Some(0.0), None, vec![]),
            // Exact tie with line 0 (same bbox) to verify earliest-ordinal tie-breaking
            make_line([100., 100., 800., 124.], Some(0.0), None, vec![]),
            // Skewed positive & negative
            make_line([100., 200., 900., 224.], Some(0.03), None, vec![]),
            make_line([100., 300., 900., 324.], Some(-0.025), None, vec![]),
            // Upside-down 180 deg
            make_line([100., 400., 800., 424.], None, Some(180.0), vec![]),
            // Vertical +90 and -90 deg
            make_line([1000., 100., 1024., 700.], None, Some(90.0), vec![]),
            make_line([1100., 100., 1124., 700.], None, Some(-90.0), vec![]),
            // Tilted vertical 75 deg
            make_line([1200., 100., 1240., 700.], None, Some(75.0), vec![]),
        ];
        let primary_para = Paragraph {
            bbox: [100., 100., 1300., 700.],
            direction: Direction::Ltr,
            lang: Some("eng".into()),
            lines: primary_lines,
        };
        let work_lines: Vec<WorkLine<'_>> = primary_para
            .lines
            .iter()
            .map(|l| WorkLine::new(l, 0, l.bbox, vec![]))
            .collect();
        let blocks = vec![WorkBlock {
            bbox: primary_para.bbox,
            paragraphs: vec![WorkParagraph {
                source: &primary_para,
                anchor: 0,
                bbox: primary_para.bbox,
                lines: work_lines,
            }],
        }];

        let query_boxes = vec![
            [120., 102., 200., 122.],
            [820., 102., 880., 122.], // dist > 0 inside block
            [200., 206., 280., 226.],
            [700., 218., 780., 238.],
            [700., 284., 780., 304.],
            [300., 402., 400., 422.],
            [1002., 200., 1022., 280.],
            [1102., 350., 1122., 450.],
            [1210., 300., 1230., 380.],
            [50., 50., 90., 70.],       // miss
            [1400., 800., 1450., 820.], // miss
        ];
        let sec_page = Page {
            bbox: [0., 0., 1600., 1000.],
            width: 1600.,
            height: 1000.,
            blocks: vec![Block {
                bbox: [0., 0., 1600., 1000.],
                paragraphs: vec![Paragraph {
                    bbox: [0., 0., 1600., 1000.],
                    direction: Direction::Ltr,
                    lang: Some("eng".into()),
                    lines: vec![make_line(
                        [0., 0., 1600., 1000.],
                        None,
                        None,
                        query_boxes.iter().copied().map(make_word).collect(),
                    )],
                }],
            }],
        };

        let index = TargetIndex::build(&blocks, &sec_page);
        for bbox in query_boxes {
            assert_eq!(
                index.find(bbox),
                target_linear(&blocks, bbox),
                "bbox={bbox:?}"
            );
        }
    }

    #[test]
    fn target_lookup_skips_index_for_empty_and_single_word_secondary_passes() {
        let primary_para = Paragraph {
            bbox: [100., 100., 800., 200.],
            direction: Direction::Ltr,
            lang: Some("eng".into()),
            lines: vec![
                make_line([100., 100., 800., 124.], Some(0.0), None, vec![]),
                make_line([100., 150., 800., 174.], Some(0.0), None, vec![]),
            ],
        };
        let work_lines: Vec<WorkLine<'_>> = primary_para
            .lines
            .iter()
            .map(|l| WorkLine::new(l, 0, l.bbox, vec![]))
            .collect();
        let blocks = vec![WorkBlock {
            bbox: primary_para.bbox,
            paragraphs: vec![WorkParagraph {
                source: &primary_para,
                anchor: 0,
                bbox: primary_para.bbox,
                lines: work_lines,
            }],
        }];
        let page_with_lines = |lines: Vec<Line>| Page {
            bbox: [0., 0., 1000., 400.],
            width: 1000.,
            height: 400.,
            blocks: vec![Block {
                bbox: [0., 0., 1000., 400.],
                paragraphs: vec![Paragraph {
                    bbox: [0., 0., 1000., 400.],
                    direction: Direction::Ltr,
                    lang: Some("eng".into()),
                    lines,
                }],
            }],
        };

        let empty_page = page_with_lines(vec![make_line(
            [100., 100., 800., 124.],
            None,
            None,
            vec![],
        )]);
        assert!(matches!(
            TargetLookup::for_pass(1, &blocks, &empty_page),
            TargetLookup::None
        ));

        let single_box = [200., 152., 300., 172.];
        let one_word_page = page_with_lines(vec![make_line(
            [100., 150., 800., 174.],
            None,
            None,
            vec![make_word(single_box)],
        )]);
        let single_lookup = TargetLookup::for_pass(1, &blocks, &one_word_page);
        assert!(matches!(single_lookup, TargetLookup::Linear));
        assert_eq!(
            single_lookup.find(&blocks, single_box),
            TargetIndex::build(&blocks, &one_word_page).find(single_box)
        );
        assert_eq!(single_lookup.find(&blocks, single_box), Some((0, 0, 1)));

        // Two words split across two lines must still build the index.
        let split_two_words_page = page_with_lines(vec![
            make_line(
                [100., 100., 800., 124.],
                None,
                None,
                vec![make_word([120., 102., 200., 122.])],
            ),
            make_line(
                [100., 150., 800., 174.],
                None,
                None,
                vec![make_word(single_box)],
            ),
        ]);
        let indexed_lookup = TargetLookup::for_pass(1, &blocks, &split_two_words_page);
        assert!(matches!(indexed_lookup, TargetLookup::Indexed(_)));
        assert_eq!(indexed_lookup.find(&blocks, single_box), Some((0, 0, 1)));

        // Primary pass never builds a lookup, and empty primary blocks need none.
        assert!(matches!(
            TargetLookup::for_pass(0, &blocks, &split_two_words_page),
            TargetLookup::None
        ));
        assert!(matches!(
            TargetLookup::for_pass(1, &[], &split_two_words_page),
            TargetLookup::None
        ));
    }
}
