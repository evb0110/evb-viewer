use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use evb_ml::page_layout::{ColumnGutter, PageLayoutAnalysis};
use layer::{Layer, LayerBlock, LayerLine};

/// Decode once per raster. Invalid grids leave recognition unchanged.
pub struct Layout<'a> {
    analysis: &'a PageLayoutAnalysis,
    grid: Vec<u8>,
    width: f64,
    height: f64,
}

impl<'a> Layout<'a> {
    pub fn new(analysis: &'a PageLayoutAnalysis, width: f64, height: f64) -> Option<Self> {
        let grid = STANDARD.decode(&analysis.role_grid_base64).ok()?;
        let len = analysis
            .grid_width
            .checked_mul(analysis.grid_height)?
            .checked_mul(9)?;
        (grid.len() == len && len > 0).then_some(Self {
            analysis,
            grid,
            width,
            height,
        })
    }

    fn scores(&self, b: Rect) -> [f64; 9] {
        let (w, h) = (self.analysis.grid_width, self.analysis.grid_height);
        let bounds = |l: f64, r: f64, size: f64, n: usize| {
            let x = ((l / size.max(1.) * n as f64).floor() as usize).min(n - 1);
            x..((r / size.max(1.) * n as f64).ceil() as usize).clamp(x + 1, n)
        };
        let xs = bounds(b[0], b[2], self.width, w);
        let ys = bounds(b[1], b[3], self.height, h);
        let scale = 1. / (xs.len() * ys.len() * 255) as f64;
        std::array::from_fn(|ch| {
            let mut sum = 0usize;
            for y in ys.clone() {
                let i = (ch * h + y) * w;
                sum += self.grid[i + xs.start..i + xs.end]
                    .iter()
                    .map(|&v| v as usize)
                    .sum::<usize>()
            }
            sum as f64 * scale
        })
    }

    pub fn bridged(&self, pages: &[Page]) -> Option<&ColumnGutter> {
        let mut best = None;
        let mut count = 1;
        for g in self
            .analysis
            .column_gutters
            .iter()
            .filter(|g| g.confidence >= 0.62)
        {
            let x = g.x as f64 * self.width;
            let n = pages
                .iter()
                .flat_map(Page::lines)
                .filter(|l| {
                    let [left, t, r, b] = l.bbox;
                    let y = (t + b) * 0.5;
                    if y < g.y_top as f64 * self.height
                        || y > g.y_bottom as f64 * self.height
                        || r <= left
                        || (x - left) / (r - left) < 0.14
                        || (r - x) / (r - left) < 0.14
                    {
                        return false;
                    }
                    let [_, heading, table, _, _, header, ..] = self.scores(l.bbox);
                    heading < 0.45 && table < 0.45 && header < 0.5
                })
                .count();
            if n > count {
                best = Some(g);
                count = n
            }
        }
        best
    }

    pub fn column_crops(&self, g: &ColumnGutter) -> [Rect; 2] {
        let dx = (self.width * 0.008).round().max(8.);
        let dy = (self.height * 0.01).round().max(8.);
        let x = (g.x as f64 * self.width).round();
        let t = (g.y_top as f64 * self.height).floor() - dy;
        let b = (g.y_bottom as f64 * self.height).ceil() + dy;
        let (t, b) = (t.max(0.), b.min(self.height));
        [
            [0., t, (x + dx).min(self.width), b],
            [(x - dx).max(0.), t, self.width, b],
        ]
    }

    pub fn filter_figures(&self, pages: &mut [Page], edits: &mut Edits) {
        if self.analysis.figure_boxes.is_empty() {
            return;
        }
        let mut old = std::mem::take(edits);
        let (mut i, mut j) = (0, 0);
        retain_lines(pages, |l| {
            let [body, heading, table, figure, _, _, caption, ..] = self.scores(l.bbox);
            let keep = figure < 0.65
                || caption >= 0.35
                || heading >= 0.4
                || table >= 0.4
                || body >= 0.5
                || (letters(l) >= 3
                    && l.words.iter().map(|w| w.confidence).sum::<f64>()
                        >= 74. * l.words.len() as f64);
            l.words.retain(|w| {
                let retain = keep
                    || self.scores(w.bbox)[3] < 0.65
                    || w.confidence >= 62. && w.text.chars().filter(|&c| letter(c)).count() >= 2;
                if retain {
                    if let Some(text) = old.remove(&i) {
                        edits.insert(j, text);
                    }
                    j += 1
                }
                i += 1;
                retain
            });
            !l.words.is_empty()
        })
    }

    pub fn table_candidates(&self) -> Vec<Rect> {
        self.analysis
            .table_boxes
            .iter()
            .filter(|b| b.confidence >= 0.55)
            .map(|b| b.bbox.map(f64::from))
            .filter(|&[x, y, r, b]| {
                let [body, _, table, ..] = self.scores([
                    x * self.width,
                    y * self.height,
                    r * self.width,
                    b * self.height,
                ]);
                let spans = self.analysis.column_gutters.iter().any(|g| {
                    g.confidence >= 0.55
                        && g.x as f64 > x + 0.15 * (r - x)
                        && (g.x as f64) < r - 0.15 * (r - x)
                        && b.min(g.y_bottom as f64) - y.max(g.y_top as f64) >= 0.6 * (b - y)
                });
                table >= 0.5 && table >= body * 1.15 && !(spans && body >= 0.4 && table < 0.8)
            })
            .take(8)
            .collect()
    }

    pub fn apply(&self, layer: &mut Layer) {
        let multi = layer.blocks.iter().any(|b| b.lines.len() > 1);
        let body_height = median(
            layer
                .blocks
                .iter()
                .filter(|b| !multi || b.lines.len() > 1)
                .flat_map(|b| &b.lines)
                .map(height)
                .collect(),
        );
        let mut blocks = vec![];
        for mut block in std::mem::take(&mut layer.blocks) {
            if block.role.is_none() && block.lines.len() > 1 {
                let first = block.lines[0].bbox;
                if first[3] <= self.height * 0.14
                    && block.lines[1].bbox[1] - first[3] >= body_height
                {
                    let [_, heading, table, _, _, header, ..] = self.scores(first);
                    if header >= 0.45 && header > heading && header > table {
                        blocks.push(LayerBlock {
                            lines: vec![block.lines.remove(0)],
                            ..Default::default()
                        })
                    }
                }
            }
            blocks.push(block);
        }
        let (mut headers, mut main, mut notes, mut footers) = (vec![], vec![], vec![], vec![]);
        let mut balance = 0isize;
        for mut block in blocks {
            let Some(bbox) = block.lines.iter().map(|l| l.bbox).reduce(union) else {
                continue;
            };
            let [body, heading, table, _, note, hf, caption, aside, _] = self.scores(bbox);
            let y = 0.5 * (bbox[1] + bbox[3]) / self.height.max(1.);
            let n = block.lines.len();
            let ratio = median(block.lines.iter().map(height).collect()) / body_height;
            let role = if block.table_cell.is_some() || table >= 0.45 && table >= body * 0.85 {
                "table"
            } else if hf >= 0.45 && (y <= 0.14 || y >= 0.86) && n <= 2 {
                if y <= 0.5 {
                    "header"
                } else {
                    "footer"
                }
            } else if caption >= 0.42 && caption >= body * 0.75 && n <= 4 {
                "caption"
            } else if note >= 0.42 && y >= 0.45 && note >= body * 0.75 {
                "note"
            } else if (heading >= 0.42 || block.role.as_deref() == Some("heading")) && n <= 3
                || heading >= 0.25 && ratio >= 1.25 && n <= 2
            {
                block.heading_level = Some(if ratio >= 1.55 {
                    1
                } else if ratio >= 1.22 {
                    2
                } else {
                    3
                });
                "heading"
            } else if aside >= 0.45 && aside >= body * 0.8 {
                "aside"
            } else {
                block.role.as_deref().unwrap_or("body")
            };
            let target = match role {
                "header" => &mut headers,
                "note" => &mut notes,
                "footer" => &mut footers,
                _ => {
                    let count = chars(&block).filter(|&c| letter(c)).count() as isize;
                    balance +=
                        if strong(&block).unwrap_or(block.lines[0].direction) == Direction::Rtl {
                            count
                        } else {
                            -count
                        };
                    &mut main
                }
            };
            block.role = Some(role.into());
            target.push((bbox, block));
        }
        for list in [&mut headers, &mut notes, &mut footers] {
            list.sort_by(|a, b| a.0[1].total_cmp(&b.0[1]))
        }
        let mut i = 0;
        while i < headers.len() {
            let mut end = i + 1;
            while end < headers.len() && headers[end].0[1] < headers[i].0[3] {
                end += 1
            }
            let row = &mut headers[i..end];
            let rtl = row.iter().find_map(|(_, b)| strong(b)) == Some(Direction::Rtl);
            row.sort_by(|a, b| {
                if rtl {
                    b.0[0].total_cmp(&a.0[0])
                } else {
                    a.0[0].total_cmp(&b.0[0])
                }
            });
            i = end;
        }
        let sure = || {
            let gutters = self.analysis.column_gutters.iter();
            gutters.filter(|g| g.confidence >= 0.55)
        };
        if let Some(g) = sure().min_by(|a, b| b.confidence.total_cmp(&a.confidence)) {
            let x = g.x as f64 * self.width;
            let slack = 0.04 * self.width;
            let side = |b: Rect| match (b[2] <= x + slack, b[0] >= x - slack) {
                (true, false) => Some(false),
                (false, true) => Some(true),
                _ => None,
            };
            // The gutter orders only the text beside it. Its faint ends can go
            // undetected, so paragraphs that follow on from it still belong to it.
            let mut top = g.y_top as f64 * self.height;
            let mut bottom = g.y_bottom as f64 * self.height;
            let mut apart: Vec<_> = main
                .iter()
                .filter(|(b, _)| side(*b).is_some())
                .map(|(b, block)| {
                    // A short block can be a form field: it must follow directly.
                    let lines = if block.lines.len() > 2 { 2. } else { 0.5 };
                    let line = median(block.lines.iter().map(height).collect());
                    (*b, lines * line)
                })
                .collect();
            loop {
                let before = apart.len();
                apart.retain(|&(b, gap)| {
                    let joins = b[1] - gap <= bottom && b[3] + gap >= top;
                    if joins {
                        top = top.min(b[1]);
                        bottom = bottom.max(b[3])
                    }
                    !joins
                });
                if apart.len() == before {
                    break;
                }
            }
            let (above, rest): (Vec<_>, Vec<_>) = main.into_iter().partition(|(b, _)| b[3] <= top);
            let (below, mut columns): (Vec<_>, Vec<_>) =
                rest.into_iter().partition(|(b, _)| b[1] >= bottom);
            columns.sort_by(|a, b| a.0[1].total_cmp(&b.0[1]));
            // Every sure gutter beside this text parts it, not only the surest one. The edge
            // where reading begins tells the column, also of a heading over two of them.
            let gutters: Vec<f64> = sure()
                .filter(|g| {
                    (g.y_top as f64) * self.height < bottom && g.y_bottom as f64 * self.height > top
                })
                .map(|g| g.x as f64 * self.width)
                // Beside a small table or a row of authors a gutter does not part the columns:
                // elsewhere their text runs across it.
                .filter(|x| {
                    !columns.iter().any(|(b, block)| {
                        block.lines.len() > 2 && b[0] < x - slack && b[2] > x + slack
                    })
                })
                .collect();
            let column = |b: Rect| {
                let passed = |&&x: &&f64| {
                    if balance > 0 {
                        x >= b[2] - slack
                    } else {
                        x <= b[0] + slack
                    }
                };
                gutters.iter().filter(passed).count()
            };
            // Spanning blocks interrupt the columns. Stable partition each band.
            for band in columns.split_mut(|(b, _)| side(*b).is_none()) {
                band.sort_by_key(|(b, _)| column(*b))
            }
            main = above;
            main.append(&mut columns);
            main.extend(below)
        }
        layer.blocks = headers
            .into_iter()
            .chain(main)
            .chain(notes)
            .chain(footers)
            .map(|(_, b)| b)
            .collect();
        layer.reindex();
    }
}

fn height(l: &LayerLine) -> f64 {
    (l.bbox[3] - l.bbox[1]).max(1.)
}

fn chars(b: &LayerBlock) -> impl Iterator<Item = char> + '_ {
    b.lines
        .iter()
        .flat_map(|l| &l.words)
        .flat_map(|w| w.text.chars())
}

fn strong(b: &LayerBlock) -> Option<Direction> {
    chars(b)
        .filter(|&c| letter(c))
        .find_map(|c| match c as u32 {
            0x590..=0x8ff | 0xfb1d..=0xfdff | 0xfe70..=0xfeff => Some(Direction::Rtl),
            0x41..=0x7a | 0xc0..=0x2af | 0x370..=0x52f | 0x1e00..=0x1eff => Some(Direction::Ltr),
            _ => (c.script() == UnicodeScriptId::Georgian).then_some(Direction::Ltr),
        })
}

fn letters(l: &Line) -> usize {
    l.words
        .iter()
        .flat_map(|w| w.text.chars())
        .filter(|&c| letter(c))
        .count()
}

fn retain_lines(pages: &mut [Page], mut keep: impl FnMut(&mut Line) -> bool) {
    for page in pages {
        page.blocks.retain_mut(|b| {
            b.paragraphs.retain_mut(|p| {
                p.lines.retain_mut(&mut keep);
                !p.lines.is_empty()
            });
            !b.paragraphs.is_empty()
        })
    }
}

pub fn offset(pages: &mut [Page], dx: f64, dy: f64) {
    let shift = |b: &mut Rect| {
        b[0] += dx;
        b[2] += dx;
        b[1] += dy;
        b[3] += dy
    };
    for b in pages.iter_mut().flat_map(|p| &mut p.blocks) {
        shift(&mut b.bbox);
        for p in &mut b.paragraphs {
            shift(&mut p.bbox);
            for l in &mut p.lines {
                shift(&mut l.bbox);
                for w in &mut l.words {
                    shift(&mut w.bbox)
                }
            }
        }
    }
}

/// Whether two boxes hold the same print. Boxes of tight lines overlap too, but
/// the middle of one line lies outside the other.
fn same_print(a: Rect, b: Rect) -> bool {
    let shared = intersection(a, b);
    let apart = ((a[1] + a[3]) - (b[1] + b[3])).abs();
    shared > 0. && shared * 3. >= area(a).min(area(b)) && apart < (a[3] - a[1]).max(b[3] - b[1])
}

/// Whether two boxes nearly coincide, so that they are one print even with two
/// spellings. Other lines, neighbours and raised signs never cover each other so.
fn same_box(a: Rect, b: Rect) -> bool {
    same_print(a, b) && intersection(a, b) * 5. >= area(a).max(area(b)) * 3.
}

fn middle(l: &Line) -> f64 {
    (l.bbox[1] + l.bbox[3]) * 0.5
}

/// Puts a line between the lines of the paragraph around it, or on its own.
fn insert(pages: &mut Vec<Page>, line: Line) {
    let y = middle(&line);
    let around = pages
        .iter_mut()
        .flat_map(|p| &mut p.blocks)
        .flat_map(|b| &mut b.paragraphs)
        .find(|p| match p.lines.as_slice() {
            [first, .., last] => first.bbox[1] < y && y < last.bbox[3],
            _ => false,
        });
    if let Some(p) = around {
        let i = p.lines.iter().position(|l| l.bbox[1] > y);
        p.lines.insert(i.unwrap_or(p.lines.len()), line);
        return;
    }
    let block = Block {
        bbox: line.bbox,
        paragraphs: vec![Paragraph {
            bbox: line.bbox,
            direction: line.direction,
            lang: line.lang.clone(),
            lines: vec![line],
        }],
    };
    match pages.last_mut() {
        Some(p) => p.blocks.push(block),
        None => pages.push(Page {
            blocks: vec![block],
            ..Default::default()
        }),
    }
}

/// Replaces the lines beside the gutter with a separate reading of each column.
/// Every print keeps exactly one reading: sure words the columns missed stay,
/// and print the page keeps outside the gutter is not added again.
pub fn replace_columns(
    full: &mut Vec<Page>,
    mut left: Vec<Page>,
    mut right: Vec<Page>,
    g: &ColumnGutter,
    width: f64,
    height: f64,
) {
    let inside =
        |l: &Line| (g.y_top as f64 * height..=g.y_bottom as f64 * height).contains(&middle(l));
    let on_left = |w: &Word| (w.bbox[0] + w.bbox[2]) * 0.5 <= g.x as f64 * width;
    let lines = || full.iter().flat_map(Page::lines);
    let replaced: usize = lines().filter(|l| inside(l)).map(letters).sum();
    let kept: Vec<Word> = lines()
        .filter(|l| !inside(l))
        .flat_map(|l| &l.words)
        .cloned()
        .collect();
    let mut recovered = 0;
    let mut found = vec![];
    for (pages, is_left) in [(&mut left, true), (&mut right, false)] {
        retain_lines(pages, |l| {
            // The crops reach a little beyond the gutter, where the page is read
            // already. A line cut by the crop's edge may read differently there.
            let beside = inside(l);
            l.words.retain(|w| {
                on_left(w) == is_left
                    && !kept.iter().any(|k| {
                        same_box(k.bbox, w.bbox)
                            || same_print(k.bbox, w.bbox) && (!beside || k.text == w.text)
                    })
            });
            recovered += letters(l);
            found.extend(l.words.iter().map(|w| w.bbox));
            !l.words.is_empty()
        });
    }
    if recovered * 4 < replaced * 3 {
        return;
    }
    let mut missed = vec![];
    retain_lines(full, |l| {
        if !inside(l) {
            return true;
        }
        for is_left in [true, false] {
            let words: Vec<_> = l
                .words
                .iter()
                .filter(|w| {
                    on_left(w) == is_left
                        && w.confidence >= 60.
                        && w.text.chars().any(|c| letter(c) || number(c))
                        && !found.iter().any(|&f| same_print(f, w.bbox))
                })
                .cloned()
                .collect();
            if let Some(bbox) = words.iter().map(|w| w.bbox).reduce(union) {
                let line = Line {
                    bbox,
                    baseline: l.baseline.map(|b| b.moved(l.bbox, bbox)),
                    words,
                    ..l.clone()
                };
                missed.push((is_left, line))
            }
        }
        false
    });
    for (is_left, line) in missed {
        insert(if is_left { &mut left } else { &mut right }, line)
    }
    let mut page = full
        .first()
        .map(|p| Page {
            bbox: p.bbox,
            width: p.width,
            height: p.height,
            blocks: vec![],
        })
        .unwrap_or(Page {
            bbox: [0., 0., width, height],
            width,
            height,
            blocks: vec![],
        });
    page.blocks = full
        .drain(..)
        .chain(left)
        .chain(right)
        .flat_map(|p| p.blocks)
        .collect();
    full.push(page)
}
