use super::*;
use evb_ml::table_grid::{TableGridAnalysis, TableWordBox};
use layer::*;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Assignment {
    pub table_id: u32,
    pub table_bbox: Rect,
    pub grid: TableGridAnalysis,
}

fn overlap(block: &LayerBlock, line: &LayerLine, b: Rect) -> f64 {
    let share = intersection(line.bbox, b) / area(line.bbox);
    if share
        >= if block.role.as_deref() == Some("table") {
            0.5
        } else {
            0.9
        }
    {
        share
    } else {
        0.
    }
}

fn owns(w: &LayerWord, b: Rect) -> bool {
    (b[0]..=b[2]).contains(&((w.bbox[0] + w.bbox[2]) * 0.5))
}

pub fn region_words(layer: &Layer, bbox: Rect) -> Vec<&LayerWord> {
    let rect = layer.pixels(bbox);
    layer
        .blocks
        .iter()
        .flat_map(|b| b.lines.iter().filter(move |l| overlap(b, l, rect) > 0.))
        .flat_map(|l| &l.words)
        .filter(|w| owns(w, rect))
        .collect()
}

/// Feed these boxes to the grid model when at least two words remain.
pub fn model_words(layer: &Layer, bbox: Rect) -> Vec<TableWordBox> {
    let [x, y, r, b] = layer.pixels(bbox);
    region_words(layer, bbox)
        .into_iter()
        .filter_map(|w| {
            let bbox = std::array::from_fn(|i| {
                let (start, end) = if i % 2 == 0 { (x, r) } else { (y, b) };
                ((w.bbox[i] - start) / (end - start).max(1.)).clamp(0., 1.) as f32
            });
            (bbox[0] < bbox[2] && bbox[1] < bbox[3]).then_some(TableWordBox { bbox })
        })
        .collect()
}

struct Captured {
    word: LayerWord,
    /// Which recognized line the word comes from.
    line: usize,
    direction: Direction,
    angle: Option<f64>,
    paragraph: bool,
}

fn sideways(angle: Option<f64>) -> bool {
    angle.unwrap_or_default().to_radians().sin().abs() > 0.5
}

/// The lines of one cell. Words of a recognized line stay together in
/// recognition order, which already follows their script.
fn cell_lines(words: Vec<Captured>) -> Vec<LayerLine> {
    let mut lines: Vec<LayerLine> = vec![];
    let mut source = None;
    for item in words {
        if source == Some(item.line) {
            let last = lines.last_mut().expect("a line is open");
            last.bbox = union(last.bbox, item.word.bbox);
            last.words.push(item.word);
        } else {
            source = Some(item.line);
            lines.push(LayerLine {
                bbox: item.word.bbox,
                direction: item.direction,
                text_angle: item.angle,
                paragraph_break: item.paragraph.then_some(true),
                words: vec![item.word],
                baseline: None,
            });
        }
    }
    // Page order says nothing about the order of sideways text.
    if !lines.iter().any(|l| sideways(l.text_angle)) {
        lines = rows(lines);
    }
    if let Some(first) = lines.first_mut() {
        first.paragraph_break = None;
    }
    lines
}

/// The one direction of the letters in `words`: `Ok(None)` without letters, an
/// error when both occur.
fn letters(words: &[LayerWord]) -> Result<Option<Direction>, ()> {
    let mut found = None;
    let chars = words.iter().flat_map(|w| w.text.chars());
    for direction in chars.filter_map(Script::of).map(Script::direction) {
        if *found.get_or_insert(direction) != direction {
            return Err(());
        }
    }
    Ok(found)
}

/// Where the words of `piece` belong among those of `line`, or `None` when the
/// page does not tell. In a line of both directions, neighbours on the page can
/// stand far apart in the text, and a number can belong to either side.
fn place(line: &LayerLine, piece: &LayerLine) -> Option<usize> {
    use Direction::{Ltr, Rtl};
    let whole = letters(&line.words);
    let own = letters(&piece.words).ok()?;
    let mixed = match (whole, own) {
        (Ok(None), Some(_)) => return None,
        (Ok(Some(a)), Some(b)) => a != b,
        (Ok(_), None) => false,
        (Err(()), _) => true,
    };
    let direction = if mixed {
        // Two lines of opposite scripts have to agree on which comes first.
        if whole.is_ok() && line.direction != piece.direction {
            return None;
        }
        own?
    } else {
        let direction = whole.ok()?.unwrap_or(line.direction);
        // Without letters in either, only the recognized direction orders them.
        let agree = whole != Ok(None) || piece.direction == direction;
        if line.direction != direction || !agree {
            return None;
        }
        direction
    };
    let of = |i: usize| {
        if mixed {
            letters(&line.words[i..=i]).ok().flatten()
        } else {
            Some(direction)
        }
    };
    let center = |i: usize| (line.words[i].bbox[0] + line.words[i].bbox[2]) * 0.5;
    let [start, _, end, _] = piece.bbox;
    let all = 0..line.words.len();
    if all.clone().any(|i| (start..=end).contains(&center(i))) {
        return None;
    }
    let by_center = |a: &usize, b: &usize| center(*a).total_cmp(&center(*b));
    let left = all.clone().filter(|&i| center(i) < start).max_by(by_center);
    let right = all.filter(|&i| center(i) > end).min_by(by_center);
    // Two numbers side by side in right-to-left text can be one number in parts,
    // read left to right, or two numbers, read right to left.
    let bare = |w: Option<&LayerWord>| w.is_some_and(|w| !w.text.chars().any(letter));
    let beside = |i: Option<usize>, own| bare(i.map(|i| &line.words[i])) && bare(own);
    let by_left = |a: &&LayerWord, b: &&LayerWord| a.bbox[0].total_cmp(&b.bbox[0]);
    if direction == Rtl
        && (beside(left, piece.words.iter().min_by(by_left))
            || beside(right, piece.words.iter().max_by(by_left)))
    {
        return None;
    }
    let after_left = |i: usize, d| if d == Ltr { i + 1 } else { i };
    let before_right = |i: usize, d| if d == Ltr { i } else { i + 1 };
    match (left, right) {
        (Some(a), Some(b)) => {
            let (x, y) = (of(a)?, of(b)?);
            let (first, second) = (after_left(a, x), before_right(b, y));
            if x != y {
                // Between two runs: the piece goes on with the one it matches.
                Some(if x == direction { first } else { second })
            } else {
                // A run of the other direction inside a line can not be split.
                (first == second && (x == direction || x == line.direction)).then_some(first)
            }
        }
        (Some(a), None) if of(a)? == direction => Some(after_left(a, direction)),
        (None, Some(b)) if of(b)? == direction => Some(before_right(b, direction)),
        (Some(_), None) => Some(if line.direction == Rtl {
            0
        } else {
            line.words.len()
        }),
        (None, Some(_)) => Some(if line.direction == Rtl {
            line.words.len()
        } else {
            0
        }),
        (None, None) => None,
    }
}

fn insert(line: &mut LayerLine, at: usize, piece: LayerLine) {
    line.bbox = union(line.bbox, piece.bbox);
    if at == 0 {
        line.paragraph_break = piece.paragraph_break;
    }
    line.words.splice(at..at, piece.words);
}

/// Joins upright lines that stand side by side, top to bottom. A piece whose
/// place in its row is not certain stays a line of its own.
fn rows(mut lines: Vec<LayerLine>) -> Vec<LayerLine> {
    lines.sort_by(|a, b| {
        a.bbox[1]
            .total_cmp(&b.bbox[1])
            .then(a.bbox[0].total_cmp(&b.bbox[0]))
    });
    let mut rows: Vec<LayerLine> = vec![];
    let mut open = 0;
    for mut line in lines {
        let holds = |a: Rect, b: Rect| (a[1]..=a[3]).contains(&((b[1] + b[3]) * 0.5));
        let Some(row) = rows.get_mut(open).filter(|row| {
            let (a, b) = (row.bbox, line.bbox);
            // Words, not whole lines: one may fill a gap in the other.
            let clear = row.words.iter().all(|w| {
                line.words.iter().all(|v| {
                    let (a, b) = (w.bbox, v.bbox);
                    let shared = a[2].min(b[2]) - a[0].max(b[0]);
                    shared <= 0.25 * (a[2] - a[0]).min(b[2] - b[0])
                })
            });
            row.text_angle.unwrap_or_default() == line.text_angle.unwrap_or_default()
                && (holds(a, b) || holds(b, a))
                && clear
        }) else {
            open = rows.len();
            rows.push(line);
            continue;
        };
        if let Some(at) = place(row, &line) {
            insert(row, at, line);
        } else if let Some(at) = place(&line, row) {
            // The smaller piece came first.
            std::mem::swap(row, &mut line);
            insert(row, at, line);
        } else {
            rows.push(line);
        }
    }
    rows
}

impl Assignment {
    fn cell(&self, w: &LayerWord, [x, y, r, b]: Rect) -> usize {
        let cx = ((w.bbox[0] + w.bbox[2]) * 0.5 - x) / (r - x).max(1.);
        let cy = ((w.bbox[1] + w.bbox[3]) * 0.5 - y) / (b - y).max(1.);
        self.grid
            .cells
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let [l, t, r, b] = c.bbox.map(f64::from);
                let dx = (l - cx).max(cx - r).max(0.);
                let dy = (t - cy).max(cy - b).max(0.);
                (i, dx.hypot(dy))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap()
            .0
    }

    fn valid(&self, layer: &Layer) -> bool {
        let g = &self.grid;
        // Without two rows on the page, paper around a single one included, the confidence is 0.
        if g.confidence < 0.48 || g.cols < 2 || g.cells.is_empty() {
            return false;
        }
        let rect = layer.pixels(self.table_bbox);
        // The grid lies along the page, so sideways lines would be cut across.
        let (mut turned, mut all) = (0, 0);
        for line in layer
            .blocks
            .iter()
            .flat_map(|b| b.lines.iter().filter(move |l| overlap(b, l, rect) > 0.))
        {
            let count = line.words.iter().filter(|w| owns(w, rect)).count();
            all += count;
            if sideways(line.text_angle) {
                turned += count
            }
        }
        if turned * 2 > all {
            return false;
        }
        // Dense unspanned columns are usually prose, not a table.
        if g.cols != 2 || g.rows < 6 || g.cells.iter().any(|c| c.row_span > 1 || c.col_span > 1) {
            return true;
        }
        let mut counts = vec![0.; g.cells.len()];
        for w in region_words(layer, self.table_bbox) {
            counts[self.cell(w, rect)] += 1.
        }
        counts.retain(|&x| x > 0.);
        counts.len() < 10 || median(counts) < 4.
    }

    fn blocks(&self, rect: Rect, items: Vec<Captured>) -> Vec<LayerBlock> {
        // Numbers do not vote. Mixed or unknown scripts keep physical order.
        let mut letters = items
            .iter()
            .flat_map(|item| item.word.text.chars())
            .filter(|&c| letter(c))
            .peekable();
        let rtl = letters.peek().is_some()
            && letters.all(|c| Script::of(c).map(Script::direction) == Some(Direction::Rtl));
        let mut cells: Vec<Vec<Captured>> = (0..self.grid.cells.len()).map(|_| vec![]).collect();
        for item in items {
            cells[self.cell(&item.word, rect)].push(item)
        }
        let mut result = vec![];
        for (cell, words) in self.grid.cells.iter().zip(cells) {
            if words.is_empty() {
                continue;
            }
            let lines = cell_lines(words);
            result.push(LayerBlock {
                role: Some("table".into()),
                heading_level: None,
                lines,
                table_cell: Some(TableCell {
                    table_id: self.table_id,
                    row: cell.row,
                    col: cell.col,
                    row_span: (cell.row_span > 1).then_some(cell.row_span),
                    col_span: (cell.col_span > 1).then_some(cell.col_span),
                }),
            })
        }
        result.sort_by_key(|b| {
            b.table_cell
                .as_ref()
                .map(|c| (c.row, if rtl { !c.col } else { c.col }))
        });
        result
    }
}

pub fn apply(layer: &mut Layer, assignments: &[Assignment]) {
    let mut tables: Vec<_> = assignments
        .iter()
        .filter(|t| t.valid(layer))
        .map(|t| (t, layer.pixels(t.table_bbox), Vec::new()))
        .collect();
    if tables.is_empty() {
        return;
    }
    // Reserve a slot at the first captured line, retaining surrounding prose.
    let mut slots = vec![];
    let mut source = 0;
    for mut block in std::mem::take(&mut layer.blocks) {
        for mut line in std::mem::take(&mut block.lines) {
            let mut best = 0.;
            let mut owner = None;
            for (i, (_, rect, _)) in tables.iter().enumerate() {
                let s = overlap(&block, &line, *rect);
                if s > best {
                    best = s;
                    owner = Some(i)
                }
            }
            let Some(i) = owner else {
                block.lines.push(line);
                continue;
            };
            source += 1;
            let (_, rect, bucket) = &mut tables[i];
            let before = bucket.len();
            for word in std::mem::take(&mut line.words) {
                if owns(&word, *rect) {
                    bucket.push(Captured {
                        word,
                        line: source,
                        direction: line.direction,
                        angle: line.text_angle,
                        paragraph: bucket.len() == before && line.paragraph_break == Some(true),
                    })
                } else {
                    line.words.push(word)
                }
            }
            if before == bucket.len() {
                block.lines.push(line);
                continue;
            }
            if let Some(bbox) = line.words.iter().map(|w| w.bbox).reduce(union) {
                if let Some(base) = &mut line.baseline {
                    base.intercept += line.bbox[3] - bbox[3];
                    base.intercept += base.slope * (bbox[0] - line.bbox[0]);
                }
                line.bbox = bbox;
                block.lines.push(line);
            }
            if before == 0 {
                if !block.lines.is_empty() {
                    let lines = std::mem::take(&mut block.lines);
                    slots.push(Ok(LayerBlock {
                        lines,
                        ..block.clone()
                    }))
                }
                slots.push(Err(i));
            }
        }
        if !block.lines.is_empty() {
            slots.push(Ok(block))
        }
    }
    for slot in slots {
        match slot {
            Ok(block) => layer.blocks.push(block),
            Err(i) => {
                let (t, b, items) = &mut tables[i];
                layer.blocks.extend(t.blocks(*b, std::mem::take(items)))
            }
        }
    }
    layer.reindex();
}
