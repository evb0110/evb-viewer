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
                    bbox,
                    text,
                    ..w.clone()
                },
                prev: boxes.get(i.wrapping_sub(1)).copied(),
                next: boxes.get(i + 1).copied(),
                extent: axis.measure(bbox),
            }
        })
        .collect()
}

fn target<'a, 'p>(blocks: &'a mut [WorkBlock<'p>], bbox: Rect) -> Option<&'a mut WorkLine<'p>> {
    let mut best = None;
    let mut gap = f64::INFINITY;
    let mut overlap = 0.;
    for b in blocks {
        for line in b.paragraphs.iter_mut().flat_map(|p| &mut p.lines) {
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
                best = Some(line)
            }
        }
    }
    best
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

pub(super) fn place<'a>(active: &[(usize, &'a Page)], passes: &[Reading]) -> Vec<WorkBlock<'a>> {
    let mut blocks = vec![];
    for &(pass, page) in active {
        let mut order = 0;
        let mut missed = vec![];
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
                        if pass != 0 {
                            if let Some(dest) = target(&mut blocks, w.bbox) {
                                dest.pieces.extend(pieces);
                                continue;
                            }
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
