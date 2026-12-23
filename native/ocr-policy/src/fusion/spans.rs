use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Span {
    pub pieces: Vec<Piece>,
    pub start: f64,
    end: f64,
    pub winner: Option<usize>,
    pub scores: BTreeMap<usize, f64>,
    pub alike: Vec<usize>,
    pub run: Option<usize>,
}

impl Span {
    pub fn kept(&self) -> impl Iterator<Item = &Piece> {
        self.pieces.iter().filter(|p| Some(p.pass) == self.winner)
    }

    fn score(&self) -> f64 {
        self.winner
            .and_then(|id| self.scores.get(&id))
            .copied()
            .unwrap_or(-1.)
    }

    fn clear(&mut self) {
        self.scores.clear();
        self.winner = None
    }

    fn measure(&mut self) {
        let mut weights = BTreeMap::new();
        for p in self.pieces.iter().filter(|p| p.owned()) {
            let weight = spacing(&p.word.text) as f64;
            if weight > 0. {
                *weights.entry(p.pass).or_insert(0.) += weight;
                *self.scores.entry(p.pass).or_default() += weight * p.word.confidence
            }
        }
        for (id, v) in &mut self.scores {
            *v /= weights[id]
        }
        self.winner = self
            .scores
            .iter()
            .min_by(|a, b| b.1.total_cmp(a.1))
            .map(|(&id, _)| id)
    }
}

fn root(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i]
    }
    i
}

/// Group transitive overlaps. A wide misreading may connect several words.
fn group(pieces: Vec<Piece>) -> Vec<Span> {
    let mut parent: Vec<_> = (0..pieces.len()).collect();
    let mut active: Vec<usize> = vec![];
    for (i, p) in pieces.iter().enumerate() {
        active.retain(|&j| pieces[j].extent.end > p.extent.start);
        for &j in &active {
            if pieces[j].extent.shares(p.extent) {
                let a = root(&mut parent, i);
                parent[a] = root(&mut parent, j)
            }
        }
        active.push(i)
    }
    let mut ids = HashMap::new();
    let mut spans = vec![];
    for (i, p) in pieces.into_iter().enumerate() {
        let index = *ids.entry(root(&mut parent, i)).or_insert_with(|| {
            spans.push(Span {
                start: p.extent.start,
                end: p.extent.end,
                ..Default::default()
            });
            spans.len() - 1
        });
        let s = &mut spans[index];
        s.end = s.end.max(p.extent.end);
        s.pieces.push(p)
    }
    for s in &mut spans {
        s.measure()
    }
    spans
}

fn slivers(spans: &mut [Span]) {
    let mut edges: Vec<_> = spans
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            s.scores.len() == 1
                && s.score() < 75.
                && s.pieces.iter().all(|p| Some(p.pass) == s.winner)
        })
        .map(|(i, s)| (i, s.score()))
        .collect();
    edges.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (i, score) in edges {
        let s = &spans[i];
        if spans.iter().any(|o| {
            let overlap = s.end.min(o.end) - s.start.max(o.start);
            s.winner != o.winner
                && overlap > 0.
                && overlap * 4. >= s.end - s.start
                && o.score() > score
        }) {
            spans[i].clear()
        }
    }
}

/// Maximize line confidence with a switch cost only for weakly supported
/// scripts. Strong readings may be displaced by ties, never by a lower score.
fn coherence(spans: &mut [Span]) {
    let strong: HashSet<_> = spans
        .iter()
        .filter(|s| s.score() >= 75.)
        .filter_map(|s| s.winner)
        .collect();
    if !strong.is_empty() {
        for s in &mut *spans {
            if s.scores.len() == 1
                && s.score() < 40.
                && s.winner.is_some_and(|id| !strong.contains(&id))
            {
                s.clear()
            }
        }
    }
    let boundary = |id| {
        if !strong.is_empty() && !strong.contains(&id) {
            20.
        } else {
            0.
        }
    };
    // Each row maps a candidate pass to its cumulative score and predecessor.
    type Row = BTreeMap<usize, (f64, usize)>;
    let mut states: Vec<(usize, Row)> = vec![];
    for (i, s) in spans.iter().enumerate().filter(|(_, s)| s.winner.is_some()) {
        let mut row = BTreeMap::new();
        let win = s.score();
        for (&id, &score) in &s.scores {
            if win >= 75. && score != win {
                continue;
            }
            let best = if let Some((_, prev)) = states.last() {
                prev.iter()
                    .map(|(&j, &(v, _))| {
                        let penalty = if id != j && (!strong.contains(&id) || !strong.contains(&j))
                        {
                            20.
                        } else {
                            0.
                        };
                        (v + score - penalty, j)
                    })
                    .max_by(|a, b| {
                        a.0.total_cmp(&b.0)
                            .then((a.1 == id).cmp(&(b.1 == id)))
                            .then(b.1.cmp(&a.1))
                    })
                    .unwrap()
            } else {
                (score - boundary(id), id)
            };
            row.insert(id, best);
        }
        states.push((i, row))
    }
    let Some((_, last)) = states.last() else {
        return;
    };
    let mut id = last
        .iter()
        .map(|(&id, &(v, _))| (id, v - boundary(id)))
        .min_by(|a, b| b.1.total_cmp(&a.1))
        .unwrap()
        .0;
    for (i, row) in states.iter().rev() {
        spans[*i].winner = Some(id);
        id = row[&id].1
    }
}

pub(super) fn syriac<'a>(
    pieces: impl Iterator<Item = &'a Piece>,
    passes: &[Reading],
) -> Option<usize> {
    if passes.len() < 2 {
        return None;
    }
    let syr = passes.iter().position(|p| p.script == Script::Syriac)?;
    let (mut weak, mut support, mut words, mut count, mut other) = (0, 0, 0, 0, 0);
    for p in pieces.filter(|p| p.owned()) {
        let n = letters(&p.word.text);
        if p.pass == syr && p.word.confidence >= 45. {
            support += n;
            weak += 1
        }
        if p.word.confidence >= 75. {
            if p.pass == syr {
                count += n;
                words += 1
            } else {
                other += n
            }
        }
    }
    (other == 0 && weak >= 2 && support >= 12 || words >= 3 && count >= 12 && count > 2 * other)
        .then_some(syr)
}

fn margin(pieces: &mut [Piece], syr: usize, axis: Axis, passes: &[Reading]) {
    if !axis.horizontal() {
        return;
    }
    let mut latin = pieces
        .iter()
        .rev()
        .filter(|p| p.pass != syr && passes[p.pass].script == Script::Latin);
    let (Some(marker), Some(neighbor)) = (latin.next(), latin.next()) else {
        return;
    };
    if marker.word.confidence < 75. || !marker.capital() {
        return;
    }
    let [l, t, r, b] = marker.word.bbox;
    let [left, _, right, _] = neighbor.word.bbox;
    let gap = l - right;
    let Some(edge) = pieces.iter_mut().rev().find(|p| p.pass == syr) else {
        return;
    };
    let [x, _, end, _] = edge.word.bbox;
    if edge.owned()
        && gap >= (b - t) / 3.
        && x < right
        && (end - r).abs() <= gap / 2.
        && (x - left).abs() <= gap / 2.
    {
        edge.word.bbox[2] = right;
        edge.extent = axis.measure(edge.word.bbox)
    }
}

fn body(spans: &mut [Span], syr: usize, passes: &[Reading]) {
    let confidence = |s: &Span, pass: usize| {
        if s.winner == Some(pass) {
            s.score()
        } else {
            0.
        }
    };
    for i in 0..spans.len() {
        let s = &spans[i];
        let Some(other) = s.winner.filter(|&w| w != syr) else {
            continue;
        };
        let score = s.score();
        if !s.scores.contains_key(&syr)
            || score >= 90.
            || (i + 1 == spans.len()
                && passes[other].script == Script::Latin
                && s.pieces.iter().any(|p| p.pass == other && p.capital()))
        {
            continue;
        }
        let neighbor = spans
            .get(i.wrapping_sub(1))
            .map_or(0., |n| confidence(n, other))
            .max(spans.get(i + 1).map_or(0., |n| confidence(n, other)));
        if score.min(neighbor) < 75. || score.max(neighbor) < 85. {
            spans[i].winner = Some(syr)
        }
    }
}

pub(super) fn decide(work: &mut WorkLine, passes: &[Reading]) {
    let mut pieces = std::mem::take(&mut work.pieces);
    pieces.retain(Piece::allowed);
    for p in &mut pieces {
        p.extent = work.axis.measure(p.word.bbox)
    }
    pieces.sort_by(|a, b| {
        a.extent
            .start
            .total_cmp(&b.extent.start)
            .then(a.extent.end.total_cmp(&b.extent.end))
            .then(a.pass.cmp(&b.pass))
            .then(a.order.cmp(&b.order))
    });
    work.syr = syriac(pieces.iter(), passes);
    if let Some(id) = work.syr {
        margin(&mut pieces, id, work.axis, passes)
    }
    let mut spans = group(pieces);
    slivers(&mut spans);
    coherence(&mut spans);
    for (i, s) in spans.iter_mut().enumerate() {
        s.alike = lookalike::candidates(s);
        s.run = s.winner.map(|_| i)
    }
    work.spans = spans
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())
}

fn is_amount(text: &str) -> bool {
    let currency = |c: char| c.general_category() == G::CurrencySymbol;
    let unsigned = text.strip_prefix(['+', '-', '−']).unwrap_or(text);
    let number = if let Some(rest) = unsigned.strip_prefix(currency) {
        rest
    } else {
        unsigned.strip_suffix(currency).unwrap_or(unsigned)
    };
    number
        .split(['.', ',', '٬', '٫', '’', '\'', ' ', '\u{a0}', '\u{202f}'])
        .all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.general_category() == G::DecimalNumber)
        })
}

fn neutral(s: &Span, anchor: usize, syr: bool, isolated: bool, has_run: bool) -> Option<usize> {
    if let [p] = s.pieces.as_slice() {
        if syr
            && p.word.confidence >= 75.
            && p.word
                .text
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(')'))
                .is_some_and(digits)
        {
            return Some(p.pass);
        }
    }
    let first = s
        .pieces
        .iter()
        .filter(|p| !has_run || p.word.text.chars().any(letter))
        .min_by_key(|p| (p.pass != anchor, p.pass))?;
    if isolated
        && s.pieces.len() == 2
        && first.word.confidence < 40.
        && first.word.text.len() == 1
        && digits(&first.word.text)
    {
        if let Some(o) = s.pieces.iter().find(|p| {
            p.pass != first.pass
                && p.word.confidence >= 85.
                && p.word.text.len() > 1
                && digits(&p.word.text)
        }) {
            return Some(o.pass);
        }
    }
    Some(first.pass)
}

pub(super) fn resolve(
    spans: &mut [Span],
    anchor: usize,
    syr: Option<usize>,
    dominant: Option<usize>,
    passes: &[Reading],
    horizontal_ltr: bool,
) {
    lookalike::resolve(spans, dominant, passes);
    if let Some(id) = syr {
        body(spans, id, passes)
    }
    // A new pass splits the source run used to recover the recognizer's order.
    // Only do that when the retained source words are already in geometric order.
    let monotone = horizontal_ltr
        && passes[anchor].direction() == Direction::Ltr
        && spans.iter().all(|s| s.winner.is_none_or(|id| id == anchor))
        && spans
            .iter()
            .flat_map(|s| s.pieces.iter().filter(|p| p.pass == anchor))
            .try_fold(0, |last, p| {
                (p.word.direction == Direction::Ltr && p.order > last).then_some(p.order)
            })
            .is_some();
    let mut next = vec![None; spans.len()];
    let mut after = None;
    for (i, s) in spans.iter().enumerate().rev() {
        next[i] = after;
        after = s.run.or(after)
    }
    let mut before: Option<usize> = None;
    for i in 0..spans.len() {
        let s = &spans[i];
        if s.run.is_some() {
            before = Some(i);
            continue;
        }
        if s.pieces.iter().any(|p| p.owned()) {
            continue;
        }
        let mut neighbors = [before, next[i]];
        if let [Some(a), Some(b)] = neighbors {
            let l = s.start - spans[a].end;
            let r = spans[b].start - s.end;
            if r < l || l == r && spans[b].winner == Some(anchor) && spans[a].winner != Some(anchor)
            {
                neighbors.reverse()
            }
        }
        let chosen = neighbors
            .into_iter()
            .flatten()
            .find(|&j| s.pieces.iter().any(|p| Some(p.pass) == spans[j].winner));
        let winner = match (chosen, s.pieces.as_slice(), before, next[i]) {
            (Some(j), _, _, _) => spans[j].winner,
            (None, [p], Some(a), Some(b))
                if monotone
                    && spans[a].winner == Some(anchor)
                    && spans[b].winner == Some(anchor)
                    && passes[p.pass].direction() == Direction::Ltr
                    && p.word.direction == Direction::Ltr
                    && spans[a].end <= s.start
                    && s.end <= spans[b].start
                    && p.word.confidence >= 85.
                    && is_amount(&p.word.text) =>
            {
                Some(p.pass)
            }
            _ => neutral(
                s,
                anchor,
                syr.is_some(),
                spans.len() == 1,
                neighbors.iter().any(Option::is_some),
            ),
        };
        spans[i].run = chosen;
        spans[i].winner = winner;
    }
}
