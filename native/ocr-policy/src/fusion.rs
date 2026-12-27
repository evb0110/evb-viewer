//! Primary owns the layout. Other passes contribute matching words and missed
//! columns. Script decisions are made on overlapping spans, then on the page.
use super::*;
use std::collections::HashSet;
use unicode_properties::GeneralCategory as G;

mod lookalike;
mod placement;
mod spans;
use placement::{Axis, Extent, WorkLine};
use spans::Span;

#[derive(Debug, Deserialize)]
pub struct Reading {
    pub script: Script,
    pub languages: Vec<String>,
    pub pages: Vec<Page>,
    /// Union of all model dictionaries in this pass, absent if any is missing.
    pub lexicon: Option<std::sync::Arc<HashSet<String>>>,
}

impl Reading {
    fn direction(&self) -> Direction {
        self.script.direction()
    }

    fn language(&self, w: &Word) -> Option<String> {
        w.lang
            .as_ref()
            .filter(|l| {
                self.languages.contains(l)
                    || l.as_str() == "grc" && self.languages.iter().any(|x| x == "ell")
            })
            .or(self.languages.first())
            .cloned()
    }
}

fn owner(passes: &[Reading], c: char) -> Option<usize> {
    let s = Script::of(c)?;
    passes.iter().position(|p| p.script == s)
}

fn letters(s: &str) -> usize {
    s.chars().filter(|&c| letter(c)).count()
}

fn spacing(s: &str) -> usize {
    s.chars()
        .filter(|c| {
            !matches!(
                c.general_category(),
                G::NonspacingMark | G::EnclosingMark | G::Format
            )
        })
        .count()
}

struct Piece {
    pass: usize,
    owner: Option<usize>,
    order: usize,
    word: Word,
    prev: Option<Rect>,
    next: Option<Rect>,
    extent: Extent,
}

impl Piece {
    fn owned(&self) -> bool {
        self.owner == Some(self.pass)
    }

    fn allowed(&self) -> bool {
        self.owner.is_none() || self.owned()
    }

    fn capital(&self) -> bool {
        let mut c = self.word.text.chars();
        c.next()
            .is_some_and(|c| c.general_category() == G::UppercaseLetter)
            && c.next().is_none()
    }

    fn follows(&self, prev: &Piece, axis: Axis) -> bool {
        prev.next
            .is_some_and(|b| axis.measure(b).shares(self.extent))
            || self
                .prev
                .is_some_and(|b| axis.measure(b).shares(prev.extent))
    }
}

type Label = (Direction, Option<String>);
fn own(p: &Piece, passes: &[Reading]) -> Label {
    let pass = &passes[p.pass];
    (pass.direction(), pass.language(&p.word))
}

fn label(pieces: &[&Piece], anchor: usize, original: Label, passes: &[Reading]) -> Label {
    let mut stats = vec![(0, false); passes.len()];
    for p in pieces.iter().filter(|p| p.owned()) {
        let entry = &mut stats[p.pass];
        entry.0 += letters(&p.word.text);
        entry.1 |= p.word.confidence >= 75.
    }
    let main = (0..passes.len())
        .max_by_key(|&i| (stats[i].0, std::cmp::Reverse(i)))
        .unwrap();
    let (a, strong) = stats[anchor];
    let (m, other_strong) = stats[main];
    let overwhelmed = passes[anchor].direction() != passes[main].direction()
        && (a <= 2 && m >= 4 * a || spans::syriac(pieces.iter().copied(), passes) == Some(main));
    if m == 0 || main == anchor || a > 0 && (!other_strong || strong) && !overwhelmed {
        original
    } else {
        (
            passes[main].direction(),
            passes[main].languages.first().cloned(),
        )
    }
}

fn labelled<'a>(spans: &'a [Span], passes: &[Reading]) -> Vec<(&'a Piece, Label)> {
    let mut result = vec![];
    for (i, s) in spans.iter().enumerate() {
        let kept: Vec<_> = s.kept().collect();
        let outside = s.run.filter(|&j| j != i).and_then(|j| {
            let r = &spans[j];
            let mut owned = r.kept().filter(|p| p.owned());
            if r.start < s.start {
                owned.max_by(|a, b| a.extent.end.total_cmp(&b.extent.end))
            } else {
                owned.next()
            }
        });
        for (k, &p) in kept.iter().enumerate() {
            let label = if p.owned() {
                own(p, passes)
            } else if p.word.text.chars().any(letter) {
                (p.word.direction, p.word.lang.clone())
            } else if let Some(o) = outside {
                own(o, passes)
            } else {
                let before = kept[..k].iter().rev().find(|e| e.owned());
                let after = kept[k + 1..].iter().find(|e| e.owned());
                let near = match (before, after) {
                    (Some(a), Some(b))
                        if p.extent.start - a.extent.end > b.extent.start - p.extent.end =>
                    {
                        Some(b)
                    }
                    _ => before.or(after),
                };
                near.map(|o| own(o, passes))
                    .unwrap_or_else(|| (p.word.direction, passes[p.pass].language(&p.word)))
            };
            result.push((p, label))
        }
    }
    result
}

fn rebuild<'a>(
    work: &'a mut WorkLine,
    dominant: Option<usize>,
    passes: &[Reading],
    paragraph: &mut Vec<&'a Piece>,
) -> Option<Line> {
    spans::resolve(&mut work.spans, work.anchor, work.syr, dominant, passes);
    let mut ordered = labelled(&work.spans, passes);
    let mut line = work.source.clone();
    (line.direction, line.lang) = label(
        &ordered.iter().map(|e| e.0).collect::<Vec<_>>(),
        work.anchor,
        (line.direction, line.lang),
        passes,
    );
    if line.direction == Direction::Rtl {
        ordered.reverse()
    }
    for run in ordered.chunk_by_mut(|a, b| a.0.pass == b.0.pass) {
        run.sort_by_key(|e| e.0.order)
    }
    line.words.clear();
    let mut previous = None;
    let mut most = 0;
    for (p, (dir, lang)) in ordered {
        paragraph.push(p);
        let count = letters(&p.word.text);
        if let Some(w) = line
            .words
            .last_mut()
            .filter(|w| w.direction == dir && previous.is_some_and(|q| p.follows(q, work.axis)))
        {
            w.cuts = None;
            w.text.push_str(&p.word.text);
            w.bbox = union(w.bbox, p.word.bbox);
            w.confidence = w.confidence.min(p.word.confidence);
            if count > most {
                w.lang = lang;
                most = count
            }
        } else {
            line.words.push(Word {
                cuts: if dir == p.word.direction {
                    p.word.cuts.clone()
                } else {
                    None
                },
                direction: dir,
                lang,
                text: p.word.text.clone(),
                bbox: p.word.bbox,
                confidence: p.word.confidence,
            });
            most = count
        }
        previous = Some(p);
    }
    let mut bbox = line.words.iter().map(|w| w.bbox).reduce(union)?;
    let cross = usize::from(!work.axis.vertical());
    bbox[cross] = bbox[cross].min(line.bbox[cross]);
    bbox[cross + 2] = bbox[cross + 2].max(line.bbox[cross + 2]);
    line.baseline = line.baseline.map(|b| b.moved(line.bbox, bbox));
    line.bbox = bbox;
    Some(line)
}

fn page(passes: &[Reading], index: usize) -> Page {
    let readers: Vec<_> = passes
        .iter()
        .enumerate()
        .filter_map(|(i, r)| r.pages.get(index).map(|p| (i, p)))
        .collect();
    let frame = readers[0].1;
    let active: Vec<_> = readers
        .iter()
        .copied()
        .filter(|(_, p)| !p.blocks.is_empty())
        .collect();
    if active.is_empty() {
        return frame.clone();
    }
    if let [(i, page)] = active.as_slice() {
        if !page
            .words()
            .flat_map(|w| w.text.chars())
            .any(|c| owner(passes, c).is_some_and(|j| j != *i))
        {
            return (*page).clone();
        }
    }
    let mut blocks = placement::place(&active, passes);
    let mut counts = vec![0; passes.len()];
    for work in blocks
        .iter_mut()
        .flat_map(|b| &mut b.paragraphs)
        .flat_map(|p| &mut p.lines)
    {
        spans::decide(work, passes);
        for s in work.spans.iter().filter(|s| s.alike.is_empty()) {
            for p in s.kept().filter(|p| p.owned()) {
                counts[p.pass] += letters(&p.word.text)
            }
        }
    }
    let total: usize = counts.iter().sum();
    let dominant = counts
        .iter()
        .position(|&n| total >= 60 && n as f64 >= 0.85 * total as f64);
    let blocks = blocks
        .into_iter()
        .filter_map(|b| {
            let paragraphs = b
                .paragraphs
                .into_iter()
                .filter_map(|mut p| {
                    let mut pieces = vec![];
                    let lines: Vec<_> = p
                        .lines
                        .iter_mut()
                        .filter_map(|l| rebuild(l, dominant, passes, &mut pieces))
                        .collect();
                    let bbox = lines.iter().map(|l| l.bbox).reduce(union)?;
                    let (direction, lang) = label(
                        &pieces,
                        p.anchor,
                        (p.source.direction, p.source.lang.clone()),
                        passes,
                    );
                    Some(Paragraph {
                        bbox,
                        direction,
                        lang,
                        lines,
                    })
                })
                .collect::<Vec<_>>();
            let bbox = paragraphs.iter().map(|p| p.bbox).reduce(union)?;
            Some(Block { bbox, paragraphs })
        })
        .collect();
    Page {
        bbox: frame.bbox,
        width: frame.width,
        height: frame.height,
        blocks,
    }
}

/// Pass order must match the plan, even when recognizers finish out of order.
pub fn fuse(passes: &[Reading]) -> Vec<Page> {
    if let [single] = passes {
        return single.pages.clone();
    }
    (0..passes.iter().map(|p| p.pages.len()).max().unwrap_or(0))
        .map(|i| page(passes, i))
        .collect()
}
