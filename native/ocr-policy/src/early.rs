//! Early print uses geometry to align character alternatives across models.
//! Dictionary search is bounded independently for each unfamiliar word.
use super::*;
use std::collections::HashSet;
use unicode_normalization::UnicodeNormalization;

pub type Dictionary = HashSet<String>;
#[derive(Debug, Default, Clone, Deserialize)]
pub struct Glyph {
    pub text: String,
    pub confidence: f64,
    pub left: f64,
    pub right: f64,
    /// In recognizer order, which breaks ties in the bounded search.
    pub choices: Vec<(String, f64)>,
}

#[derive(Debug, Deserialize)]
pub struct GlyphWord {
    pub chars: Vec<Glyph>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlyphLine {
    #[serde(rename = "box")]
    pub bbox: Rect,
    pub letter_height: f64,
    pub words: Vec<GlyphWord>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Readings {
    pub base: Vec<GlyphLine>,
    pub long_s: Vec<GlyphLine>,
    pub ligatures: Vec<GlyphLine>,
}

#[derive(Debug, Serialize)]
pub struct Edit {
    pub word: usize,
    pub from: String,
    pub to: String,
}

pub fn key(s: &str) -> String {
    s.nfd()
        .filter(|&c| !mark(c))
        .flat_map(char::to_lowercase)
        .collect::<String>()
        .replace('ſ', "s")
        .replace('æ', "ae")
        .replace('œ', "oe")
        .replace('j', "i")
        .replace('v', "u")
}

pub fn dictionary(words: impl IntoIterator<Item = impl AsRef<str>>, latin: bool) -> Dictionary {
    words
        .into_iter()
        .map(|s| key(s.as_ref()))
        .filter(|s| {
            !s.is_empty()
                && (!latin
                    || s.match_indices('f')
                        .all(|(i, _)| s[i + 1..].starts_with(|c| "aeiouylrf".contains(c))))
        })
        .collect()
}

fn count(s: &str, c: char) -> usize {
    s.chars()
        .zip(s.chars().skip(1))
        .filter(|&(a, b)| a == c && letter(b))
        .count()
}

pub fn signature<'a>(words: impl IntoIterator<Item = &'a str>) -> bool {
    let (f, s) = words
        .into_iter()
        .fold((0, 0), |(f, s), w| (f + count(w, 'f'), s + count(w, 's')));
    f + s >= 30 && f * 100 >= 45 * (f + s)
}

fn text(chars: &[Glyph]) -> String {
    chars.iter().map(|g| g.text.as_str()).collect()
}

fn votes(lines: &[GlyphLine]) -> usize {
    lines
        .iter()
        .flat_map(|l| &l.words)
        .flat_map(|w| &w.chars)
        .map(|g| g.text.matches('ſ').count())
        .sum()
}

pub fn project(pages: &[Page]) -> Vec<GlyphLine> {
    pages
        .iter()
        .flat_map(Page::lines)
        .map(|l| GlyphLine {
            bbox: l.bbox,
            letter_height: l.letter_height.unwrap_or(l.bbox[3] - l.bbox[1]),
            words: l
                .words
                .iter()
                .filter(|w| !w.text.is_empty())
                .map(|w| GlyphWord {
                    chars: w
                        .text
                        .nfc()
                        .map(|c| Glyph {
                            text: c.into(),
                            confidence: w.confidence,
                            left: w.bbox[0],
                            right: w.bbox[2],
                            choices: vec![],
                        })
                        .collect(),
                })
                .collect(),
        })
        .filter(|l| !l.words.is_empty())
        .collect()
}

fn normalized(word: &GlyphWord) -> Vec<Glyph> {
    let mut out = vec![];
    let mut rest = word.chars.as_slice();
    while let Some((first, tail)) = rest.split_first() {
        let n = tail.iter().take_while(|g| g.text.chars().all(mark)).count();
        let group = &rest[..=n];
        rest = &tail[n..];
        let mut g = first.clone();
        for m in &tail[..n] {
            g.left = g.left.min(m.left);
            g.right = g.right.max(m.right)
        }
        for c in text(group).nfc() {
            g.text = c.into();
            out.push(g.clone());
            g.choices.clear()
        }
    }
    out
}

fn flattened(line: &GlyphLine) -> (Vec<Glyph>, Vec<std::ops::Range<usize>>) {
    let mut ranges = vec![];
    let mut out = vec![];
    for w in &line.words {
        if !out.is_empty() {
            out.push(Glyph {
                text: " ".into(),
                confidence: 100.,
                ..Default::default()
            })
        }
        let start = out.len();
        out.extend(normalized(w));
        ranges.push(start..out.len());
    }
    (out, ranges)
}

fn cost(a: &str, b: &str) -> f64 {
    if a == b {
        0.
    } else if a == " " || b == " " {
        2.5
    } else if a.chars().any(letter) == b.chars().any(letter) {
        1.
    } else {
        1.6
    }
}

#[derive(Default, Clone)]
struct Match {
    glyphs: Vec<Glyph>,
    substitution: bool,
}

fn align(base: &[Glyph], other: &GlyphLine) -> Option<Vec<Match>> {
    let (chars, _) = flattened(other);
    let (mut i, mut j) = (base.len(), chars.len());
    if i == 0 || i >= 1000 || j >= 1000 {
        return None;
    }
    let width = j + 1;
    let mut d = vec![0.; (i + 1) * width];
    for (x, v) in d[..width].iter_mut().enumerate() {
        *v = x as f64
    }
    for (row, a) in base.iter().enumerate() {
        let k = (row + 1) * width;
        d[k] = (row + 1) as f64;
        for (col, b) in chars.iter().enumerate() {
            let p = k + col + 1;
            d[p] = (d[p - 1 - width] + cost(&a.text, &b.text))
                .min(d[p - width] + 1.)
                .min(d[p - 1] + 1.)
        }
    }
    if d[i * width + j] > 0.5 * i.max(j) as f64 {
        return None;
    }
    let mut out = vec![Match::default(); i];
    while i > 0 || j > 0 {
        let p = i * width + j;
        if i > 0 && j > 0 && d[p] == d[p - 1 - width] + cost(&base[i - 1].text, &chars[j - 1].text)
        {
            i -= 1;
            j -= 1;
            out[i].substitution = true;
            out[i].glyphs.push(chars[j].clone())
        } else if i > 0 && d[p] == d[p - width] + 1. {
            i -= 1
        } else {
            j -= 1;
            out[i.saturating_sub(1)].glyphs.push(chars[j].clone())
        }
    }
    for m in &mut out {
        m.glyphs.reverse();
        m.substitution &= m.glyphs.len() == 1
    }
    Some(out)
}

fn overlap(a: Rect, b: Rect) -> f64 {
    intersection(a, b) / area(a).min(area(b))
}

pub fn aligned(base: &[Page], other: &[GlyphLine]) -> bool {
    for l in base.iter().flat_map(Page::lines) {
        for o in other.iter().filter(|o| overlap(l.bbox, o.bbox) > 0.5) {
            let mut chars = vec![];
            let mut targets = vec![];
            for w in l
                .words
                .iter()
                .filter(|w| w.bbox[0] < o.bbox[2] && w.bbox[2] > o.bbox[0])
            {
                if !chars.is_empty() {
                    chars.push(Glyph {
                        text: " ".into(),
                        ..Default::default()
                    })
                }
                let mut iter = w.text.nfc().peekable();
                while let Some(c) = iter.next() {
                    if c == 'f' && iter.peek().is_some_and(|&c| letter(c)) {
                        targets.push((chars.len(), w.bbox))
                    }
                    chars.push(Glyph {
                        text: c.into(),
                        ..Default::default()
                    })
                }
            }
            if targets.is_empty() {
                continue;
            }
            if let Some(entries) = align(&chars, o) {
                for (i, b) in targets {
                    let e = &entries[i];
                    if e.substitution
                        && e.glyphs[0].text == "ſ"
                        && e.glyphs[0].left < b[2]
                        && e.glyphs[0].right > b[0]
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub fn confirms(base: &[Page], other: &[GlyphLine]) -> bool {
    let f: usize = base
        .iter()
        .flat_map(Page::words)
        .map(|w| count(&w.text.nfc().collect::<String>(), 'f'))
        .sum();
    f > 0 && votes(other) * 5 >= f && aligned(base, other)
}

fn best(base: &[Glyph], bbox: Rect, other: &[GlyphLine]) -> Option<Vec<Match>> {
    let l = other
        .iter()
        .map(|l| (overlap(bbox, l.bbox), l))
        .filter(|(s, _)| *s > 0.5)
        .min_by(|a, b| b.0.total_cmp(&a.0))?
        .1;
    align(base, l)
}

#[derive(Clone)]
struct Slot {
    g: Glyph,
    settled: bool,
    height: f64,
}

fn one(s: &str, set: &str) -> bool {
    s.chars().count() == 1 && set.contains(s)
}

fn vote(s: &str) -> String {
    s.nfc().collect::<String>().replace('ſ', "f")
}

fn merge(l: &GlyphLine, r: &Readings, dict: &Dictionary) -> Vec<Vec<Slot>> {
    let (flat, ranges) = flattened(l);
    let long = best(&flat, l.bbox, &r.long_s);
    let lig = best(&flat, l.bbox, &r.ligatures);
    let mut words = vec![];
    for range in ranges {
        let start = range.start;
        let word = &flat[range];
        let old = |i: usize| {
            long.as_ref()
                .map_or(&[][..], |v| v[start + i].glyphs.as_slice())
        };
        let french = |i: usize| {
            lig.as_ref()
                .map_or(&[][..], |v| v[start + i].glyphs.as_slice())
        };
        let mut slots: Vec<_> = word
            .iter()
            .cloned()
            .map(|g| Slot {
                g,
                settled: false,
                height: l.letter_height,
            })
            .collect();
        if long.is_some() && lig.is_some() {
            let mut voted = slots.clone();
            for (i, s) in voted.iter_mut().enumerate() {
                let a = vote(&text(old(i)));
                if a == vote(&text(french(i))) && a != vote(&s.g.text) {
                    s.g.text = a
                }
            }
            let letters = |slots: &[Slot]| {
                slots
                    .iter()
                    .flat_map(|s| s.g.text.chars())
                    .filter(|&c| letter(c) || c.is_whitespace())
                    .collect::<String>()
            };
            let before = letters(&slots);
            if before == letters(&voted) || !dict.contains(&key(&before)) {
                slots = voted
            }
        }
        let len = word.iter().filter(|g| g.text.chars().any(letter)).count();
        for (i, s) in slots.iter_mut().enumerate() {
            let a = old(i);
            let b = french(i);
            let t = &mut s.g.text;
            if let [g] = a {
                if one(t, "fltsíir")
                    && (g.text == "ſ"
                        || one(&g.text, "fl")
                            && g.choices.iter().any(|(c, p)| c == "ſ" && *p >= 40.))
                {
                    *t = "ſ".into();
                    s.settled = true
                }
            }
            if let Some(g) = b.iter().find(|g| one(&g.text, "æœÆŒ")) {
                *t = g.text.clone() + if t.ends_with(' ') { " " } else { "" };
                s.settled = true
            }
            if let [g] = a {
                if one(&g.text, "àèìòù")
                    && (len >= 4 || !t.nfd().eq(t.chars()))
                    && key(&g.text) == key(t)
                {
                    t.clone_from(&g.text)
                }
            }
            if one(t, "35")
                && word.len() == 1
                && [a, b].iter().any(|v| v.len() == 1 && v[0].text == ";")
            {
                *t = ";".into()
            }
        }
        for i in 0..slots.len() {
            if one(slots[i].g.text.trim(), "æœÆŒ") {
                for j in [i.wrapping_sub(1), i + 1] {
                    if let Some(s) = slots.get_mut(j) {
                        if !s.settled && french(j).is_empty() && one(&s.g.text, "aezxAEZX") {
                            s.g.text.clear()
                        }
                    }
                }
            }
        }
        words.push(slots);
    }
    words
}

const CT: &str = "é€&QG@ć£¢dèêCq6";
fn options(s: &Slot, followed_by_t: bool) -> Vec<(String, f64)> {
    let mut out = vec![(s.g.text.clone(), 0.)];
    if s.settled {
        return out;
    }
    let mut chars = s.g.text.chars();
    let Some(head) = chars.next() else { return out };
    let tail = chars.as_str();
    let mut add = |a: &str, cost: f64| {
        let t = a.to_owned() + tail;
        if let Some((_, v)) = out.iter_mut().find(|(x, _)| x == &t) {
            *v = v.min(cost)
        } else {
            out.push((t, cost))
        }
    };
    for (choice, conf) in &s.g.choices {
        if *conf >= 10. && choice.chars().any(letter) && choice != &head.to_string() {
            add(choice, ((s.g.confidence - conf) / 50.).max(0.05))
        }
    }
    if head == 'f' {
        add("ſ", 0.6)
    } else if matches!(head, 'l' | 't') {
        add("ſ", 1.)
    }
    if CT.contains(head) {
        add("c", 0.5);
        add("ct", if followed_by_t { 0.6 } else { 0.4 })
    }
    match head {
        't' => add("ct", 0.8),
        'z' | 'x' | '’' | '\'' => add("æ", 0.5),
        'e' => add("c", 1.),
        'c' => add("e", 1.),
        'å' | 'á' => add("â", 0.2),
        'ü' => add("ù", 0.2),
        'é' => add("è", 0.3),
        _ => {}
    }
    out
}

struct Search<'a> {
    dict: &'a Dictionary,
    options: Vec<Vec<(String, f64)>>,
    best: Option<(f64, Vec<String>)>,
    steps: usize,
}

impl Search<'_> {
    fn visit(&mut self, chosen: &mut Vec<String>, cost: f64, changes: usize) {
        self.steps += 1;
        if self.steps > 20_000 || cost > 2.5 || self.best.as_ref().is_some_and(|b| cost >= b.0) {
            return;
        }
        let i = chosen.len();
        if i == self.options.len() {
            if self.dict.contains(&key(&chosen.concat())) {
                self.best = Some((cost, chosen.clone()))
            }
            return;
        }
        for j in 0..self.options[i].len() {
            let (t, price) = &self.options[i][j];
            let n = changes + usize::from(*price > 0.);
            if n <= 3 {
                chosen.push(t.clone());
                self.visit(chosen, cost + price, n);
                chosen.pop();
            }
        }
    }
}

fn spelling(slots: &[Slot]) -> String {
    slots.iter().map(|s| s.g.text.as_str()).collect()
}

fn restore_spaces(slots: &mut [Slot], dict: &Dictionary) {
    let is_word = |v: &[Slot]| {
        let s = spelling(v);
        (v.len() >= 2 || one(&s, "aàeèoô")) && dict.contains(&key(&s))
    };
    let upper = |s: &Slot| s.g.text != s.g.text.to_lowercase();
    let capitals: Vec<_> = (1..slots.len())
        .filter(|&i| upper(&slots[i]) && slots[i - 1].g.text != slots[i - 1].g.text.to_uppercase())
        .collect();
    if !capitals.is_empty() {
        let mut from = 0;
        for to in capitals.into_iter().chain([slots.len()]) {
            let part = &mut slots[from..to];
            if !is_word(part) {
                restore_spaces(part, dict)
            }
            if from > 0 {
                part[0].g.text.insert(0, ' ')
            }
            from = to;
        }
        return;
    }
    if slots.iter().filter(|s| upper(s)).count() >= 2 {
        return;
    }
    let gap = |i: usize| slots[i].g.left - slots[i - 1].g.right >= 0.15 * slots[i].height;
    let mut cuts = vec![];
    for i in 1..slots.len() {
        if !gap(i) || !is_word(&slots[..i]) {
            continue;
        }
        if is_word(&slots[i..]) {
            cuts = vec![i];
            break;
        }
        if cuts.is_empty() {
            if let Some(j) = (i + 1..slots.len())
                .find(|&j| gap(j) && is_word(&slots[i..j]) && is_word(&slots[j..]))
            {
                cuts = vec![i, j]
            }
        }
    }
    for i in cuts {
        slots[i].g.text.insert(0, ' ')
    }
}

fn decode(mut letters: Vec<Slot>, dict: &Dictionary, joined: bool) -> Vec<Slot> {
    if letters.is_empty() || dict.contains(&key(&spelling(&letters))) {
        return letters;
    }
    if letters.len() <= 30 {
        let options = letters
            .iter()
            .enumerate()
            .map(|(i, s)| {
                options(
                    s,
                    letters
                        .get(i + 1)
                        .is_some_and(|n| n.g.text.starts_with('t')),
                )
            })
            .collect();
        let mut search = Search {
            dict,
            options,
            best: None,
            steps: 0,
        };
        search.visit(&mut vec![], 0., 0);
        if let Some((_, texts)) = search.best {
            for (s, t) in letters.iter_mut().zip(texts) {
                s.g.text = t
            }
            return letters;
        }
    }
    if !joined {
        restore_spaces(&mut letters, dict)
    }
    letters
}

fn split(word: Vec<Slot>) -> Vec<Vec<Slot>> {
    let mut parts = vec![vec![]];
    for slot in word {
        for (i, t) in slot.g.text.split(' ').enumerate() {
            if i > 0 {
                parts.push(vec![])
            }
            if t.is_empty() && !slot.g.text.is_empty() {
                continue;
            }
            let mut s = slot.clone();
            s.g.text = t.into();
            if i > 0 {
                s.settled = true;
                s.g.choices.clear()
            }
            parts.last_mut().unwrap().push(s);
        }
    }
    parts.retain(|p| !p.is_empty());
    parts
}

fn latinize(part: &mut [Slot]) {
    for i in 0..part.len() {
        let next = part.get(i + 1).map(|s| key(&s.g.text)).unwrap_or_default();
        let t = &mut part[i].g.text;
        if t == "f" && next.starts_with(|c| "bcdghjkmnpqstvwxz".contains(c)) {
            *t = "ſ".into()
        }
        if t == "ć" && next.starts_with('t') {
            *t = "c".into()
        }
        *t = t.replacen('ü', "ù", 1).replacen('å', "â", 1)
    }
}

/// A line-end hyphen joins two parts for dictionary lookup only. Preserve the
/// original word ordinals and boxes even when a vote restores internal spaces.
pub fn edits(r: &Readings, dict: &Dictionary, latin: bool) -> Vec<Edit> {
    let originals: Vec<_> = r
        .base
        .iter()
        .flat_map(|l| &l.words)
        .map(|w| text(&w.chars))
        .collect();
    if votes(&r.long_s) * 5 < originals.iter().map(|s| count(s, 'f')).sum() {
        return vec![];
    }
    let mut parts = vec![];
    let mut word = 0;
    for (line, l) in r.base.iter().enumerate() {
        for w in merge(l, r, dict) {
            for part in split(w) {
                parts.push((line, word, part))
            }
            word += 1
        }
    }
    let mut i = 0;
    while i < parts.len() {
        let joined = parts.get(i + 1).is_some_and(|p| p.0 == parts[i].0 + 1)
            && parts[i].2.last().is_some_and(|s| s.g.text == "-");
        let end = i + 1 + usize::from(joined);
        let mut indices = vec![];
        for (j, (_, _, part)) in parts.iter().enumerate().take(end).skip(i) {
            let Some(start) = part.iter().position(|s| s.g.text.chars().any(letter)) else {
                continue;
            };
            let last = part
                .iter()
                .rposition(|s| s.g.text.chars().any(letter) || one(&s.g.text, CT))
                .unwrap();
            indices.extend(
                (start..=last)
                    .filter(|&k| !part[k].g.text.is_empty())
                    .map(|k| (j, k)),
            );
        }
        let letters = indices
            .iter()
            .map(|&(j, k)| parts[j].2[k].clone())
            .collect();
        for ((j, k), s) in indices.into_iter().zip(decode(letters, dict, joined)) {
            parts[j].2[k] = s
        }
        i = end
    }
    let mut output = vec![String::new(); originals.len()];
    for (_, word, mut part) in parts {
        if latin {
            latinize(&mut part)
        }
        output[word].push(' ');
        output[word].push_str(&spelling(&part))
    }
    originals
        .into_iter()
        .zip(output)
        .enumerate()
        .filter_map(|(word, (from, raw))| {
            let to = raw.split_whitespace().collect::<Vec<_>>().join(" ");
            (!to.is_empty() && to != from && !from.nfc().eq(to.chars())).then_some(Edit {
                word,
                from,
                to,
            })
        })
        .collect()
}
