//! Single owner for line-end hyphenation decisions across Copy, Copy with page
//! number, OCR layout, and Word export.
//!
//! Rules (checked after paragraph/page boundaries):
//! 1. Soft hyphen (`U+00AD`) joins non-digit words; emits a space on digits or
//!    non-words.
//! 2. Non-word hyphen (`"foo -\nbar"`) emits a space.
//! 3. Hard hyphen (`-` / `U+2010`) with any digit (`"1914-\n1918"`, `"COVID-\n19"`)
//!    stays tight and never joins.
//! 4. Hard hyphen between letters consults already-extracted/resident text
//!    (excluding pending spans themselves, sentence-initial case-insensitive;
//!    joined form wins over hyphenated form).
//! 5. Without evidence, joins iff both sides are letters of the same script
//!    (Latin, Cyrillic, or same Unicode block) and the right side starts
//!    lowercase; otherwise keeps the hyphen tight.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Caps extra-evidence scanning outside the copied text (e.g. resident pages on
/// the window thread) so short copies stay sub-millisecond even with large caches.
const MAX_EXTRA_EVIDENCE_BYTES: usize = 2 << 20;

#[derive(Default)]
struct FastHash(u64);

impl Hasher for FastHash {
    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        const K: u64 = 0x517cc1b727220a95;
        let mut h = self.0;
        while bytes.len() >= 8 {
            let chunk = u64::from_ne_bytes(bytes[..8].try_into().unwrap());
            h = (h.rotate_left(5) ^ chunk).wrapping_mul(K);
            bytes = &bytes[8..];
        }
        for &b in bytes {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
        }
        self.0 = h;
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHash>>;

#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingHyphen {
    pub(crate) word_start: usize,
    pub(crate) hyphen_byte: usize,
    pub(crate) hyphen_len: u8,
    pub(crate) word_end: usize,
}

pub(crate) enum StreamStep {
    JoinNow {
        hyphen_len: usize,
    },
    KeepHyphenNow,
    DeferHardHyphen {
        left_start: usize,
        hyphen_len: u8,
        right_end: usize,
    },
    Space,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineJoin {
    Join,
    KeepHyphen,
    Space,
}

#[inline]
fn is_hard_hyphen(c: char) -> bool {
    matches!(c, '-' | '\u{2010}')
}

/// Fast 1-byte guard for whether `text` could end with `-`, `U+2010`, or `U+00AD`.
#[inline]
pub(crate) fn maybe_ends_hyphen(text: &str) -> bool {
    matches!(text.as_bytes().last(), Some(b'-' | 0x90 | 0xAD))
}

pub(crate) fn ends_line_hyphen(line: &str) -> bool {
    let mut chars = line.trim_end().chars().rev();
    matches!(chars.next(), Some('-' | '\u{2010}' | '\u{00ad}'))
        && chars.next().is_some_and(char::is_alphanumeric)
}

pub(crate) fn has_line_break_hyphen(left: &str, right: &str) -> bool {
    !matches!(
        classify_stream(left.trim_end(), right.trim_start()),
        StreamStep::Space
    )
}

fn script_of(c: char) -> u32 {
    match c as u32 {
        0x0041..=0x024F | 0x1E00..=0x1EFF => 1, // Latin
        0x0400..=0x052F => 2,                   // Cyrillic
        cp => (cp >> 7) | 0x8000,
    }
}

fn part_script(part: &str) -> Option<u32> {
    let mut script = None;
    for c in part.chars() {
        if c.is_alphabetic() {
            let s = script_of(c);
            if *script.get_or_insert(s) != s {
                return None;
            }
        } else if !is_hard_hyphen(c) {
            return None;
        }
    }
    script
}

fn fallback_join(left: &str, right: &str) -> bool {
    right.chars().next().is_some_and(char::is_lowercase)
        && matches!((part_script(left), part_script(right)), (Some(a), Some(b)) if a == b)
}

#[inline]
fn left_word_scan(before: &str) -> Option<(usize, bool)> {
    let (mut i, mut has_digit, mut saw_any) = (before.len(), false, false);
    let mut iter = before.char_indices().rev().peekable();
    while let Some((idx, c)) = iter.next() {
        if c.is_alphanumeric() {
            has_digit |= c.is_numeric();
            saw_any = true;
            i = idx;
        } else if saw_any
            && is_hard_hyphen(c)
            && iter.peek().is_some_and(|&(_, p)| p.is_alphanumeric())
        {
            i = idx;
        } else {
            break;
        }
    }
    saw_any.then_some((i, has_digit))
}

#[inline]
fn right_word_scan(next_line: &str) -> Option<(usize, bool)> {
    let (mut end, mut has_digit, mut saw_any) = (0, false, false);
    let mut iter = next_line.char_indices().peekable();
    while let Some((idx, c)) = iter.next() {
        if c.is_alphanumeric() {
            has_digit |= c.is_numeric();
            saw_any = true;
            end = idx + c.len_utf8();
        } else if saw_any
            && is_hard_hyphen(c)
            && iter.peek().is_some_and(|&(_, n)| n.is_alphanumeric())
        {
            end = idx + c.len_utf8();
        } else {
            break;
        }
    }
    saw_any.then_some((end, has_digit))
}

#[inline]
pub(crate) fn classify_stream(left: &str, right: &str) -> StreamStep {
    let b = left.as_bytes();
    let len = b.len();
    let (soft, hlen) = match b.last().copied() {
        Some(b'-') => (false, 1usize),
        Some(0xAD) if len >= 2 && b[len - 2] == 0xC2 => (true, 2),
        Some(0x90) if len >= 3 && b[len - 3] == 0xE2 && b[len - 2] == 0x80 => (false, 3),
        _ => return StreamStep::Space,
    };
    let (Some((left_start, left_digit)), Some((right_end, right_digit))) =
        (left_word_scan(&left[..len - hlen]), right_word_scan(right))
    else {
        return StreamStep::Space;
    };
    if left_digit || right_digit {
        return if soft {
            StreamStep::Space
        } else {
            StreamStep::KeepHyphenNow
        };
    }
    if soft {
        StreamStep::JoinNow { hyphen_len: hlen }
    } else {
        StreamStep::DeferHardHyphen {
            left_start,
            hyphen_len: hlen as u8,
            right_end,
        }
    }
}

fn canonical_first_lower(token: &str) -> String {
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars();
    if let Some(first) = chars.next() {
        out.extend(first.to_lowercase());
    }
    for c in chars {
        out.push(if c == '\u{2010}' { '-' } else { c });
    }
    out
}

#[inline]
fn lookup_normalized<F: FnMut(&str)>(token: &str, mut f: F) {
    if token.chars().next().is_some_and(|c| !c.is_uppercase()) && !token.contains('\u{2010}') {
        f(token);
    } else if !token.is_empty() {
        f(&canonical_first_lower(token));
    }
}

#[inline]
fn at_word_edge(text: &str, pos: usize, before: bool) -> bool {
    let (first, second) = if before {
        let mut it = text[..pos].chars().rev();
        (it.next(), it.next())
    } else {
        let mut it = text[pos..].chars();
        (it.next(), it.next())
    };
    match first {
        None => true,
        Some(c) if c.is_alphanumeric() => false,
        Some(c) if is_hard_hyphen(c) => second.is_none_or(|p| !p.is_alphanumeric()),
        Some(_) => true,
    }
}

#[inline]
fn is_excluded(pos: usize, pending: &[PendingHyphen], idx: &mut usize) -> bool {
    while *idx < pending.len() && pending[*idx].word_end <= pos {
        *idx += 1;
    }
    *idx < pending.len() && pos >= pending[*idx].word_start
}

/// 8-byte SWAR search for ASCII `'-'` in `bytes[i..]`.
#[inline]
fn find_ascii_hyphen(bytes: &[u8], mut i: usize) -> Option<usize> {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    const MASK: u64 = u64::from_ne_bytes([b'-'; 8]);
    while i + 8 <= bytes.len() {
        let x = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap()) ^ MASK;
        let hit = x.wrapping_sub(LO) & !x & HI;
        if hit != 0 {
            return Some(i + (hit.trailing_zeros() >> 3) as usize);
        }
        i += 8;
    }
    (i..bytes.len()).find(|&k| bytes[k] == b'-')
}

struct Candidate {
    joined_key: String,
    fallback_join: bool,
    hyphenated_seen: bool,
    joined_seen: bool,
}

#[derive(Default)]
struct Resolver {
    candidates: Vec<Candidate>,
    hyphen_map: FastMap<String, Vec<u32>>,
    hyphen_len_mask: u64,
    unresolved_hyphens: usize,
    joined_map: FastMap<String, Vec<u32>>,
    joined_len_mask: u64,
    unresolved_joined: usize,
}

impl Resolver {
    fn record_len(mask: &mut u64, key: &str) {
        *mask |= 1u64 << key.len().min(63);
        if let Some(first) = key.chars().next()
            && !first.is_ascii()
        {
            for u in first.to_uppercase() {
                let alt = key.len() + u.len_utf8() - first.len_utf8();
                *mask |= 1u64 << alt.min(63);
            }
        }
    }

    fn insert(&mut self, left: &str, right: &str) -> u32 {
        let id = self.candidates.len() as u32;
        let fb = fallback_join(left, right);
        self.candidates.push(Candidate {
            joined_key: canonical_first_lower(&format!("{left}{right}")),
            fallback_join: fb,
            hyphenated_seen: false,
            joined_seen: false,
        });
        if fb {
            let hy_key = canonical_first_lower(&format!("{left}-{right}"));
            Self::record_len(&mut self.hyphen_len_mask, &hy_key);
            self.hyphen_map.entry(hy_key).or_default().push(id);
            self.unresolved_hyphens += 1;
        }
        id
    }

    fn scan_hyphen_hits(
        &mut self,
        text: &str,
        pending: &[PendingHyphen],
        hlen: usize,
        mut next_hit: impl FnMut(&str, usize) -> Option<usize>,
    ) {
        let (mut cursor, mut excl) = (0usize, 0usize);
        while self.unresolved_hyphens > 0
            && let Some(hpos) = next_hit(text, cursor)
        {
            if is_excluded(hpos, pending, &mut excl) {
                cursor = pending[excl].word_end;
                continue;
            }
            let after = hpos + hlen;
            if let (Some((start, _)), Some((rlen, _))) = (
                left_word_scan(&text[..hpos]),
                right_word_scan(&text[after..]),
            ) {
                let end = after + rlen;
                let tok = &text[start..end];
                if (self.hyphen_len_mask & (1u64 << tok.len().min(63))) != 0 {
                    lookup_normalized(tok, |key| {
                        if let Some(ids) = self.hyphen_map.get(key) {
                            for &id in ids {
                                let c = &mut self.candidates[id as usize];
                                if !c.hyphenated_seen {
                                    c.hyphenated_seen = true;
                                    self.unresolved_hyphens -= 1;
                                }
                            }
                        }
                    });
                }
                cursor = end;
            } else {
                cursor = after;
            }
        }
    }

    fn scan_hyphens(&mut self, text: &str, pending: &[PendingHyphen]) {
        if self.unresolved_hyphens == 0 || text.is_empty() {
            return;
        }
        self.scan_hyphen_hits(text, pending, 1, |t, c| find_ascii_hyphen(t.as_bytes(), c));
        self.scan_hyphen_hits(text, pending, '\u{2010}'.len_utf8(), |t, c| {
            t[c..].find('\u{2010}').map(|rel| c + rel)
        });
    }

    fn find_joined_in(key: &str, text: &str, pending: &[PendingHyphen]) -> bool {
        let Some(first) = key.chars().next() else {
            return false;
        };
        let tail = &key[first.len_utf8()..];
        let (mut pos, mut excl) = (0usize, 0usize);
        while let Some(rel) = text[pos..].find(tail) {
            let tail_start = pos + rel;
            if is_excluded(tail_start, pending, &mut excl) {
                pos = pending[excl].word_end;
                continue;
            }
            if tail_start > 0
                && at_word_edge(text, tail_start + tail.len(), false)
                && let Some(prev) = text[..tail_start].chars().next_back()
                && at_word_edge(text, tail_start - prev.len_utf8(), true)
            {
                let mut lower = prev.to_lowercase();
                if lower.next() == Some(first) && lower.next().is_none() {
                    return true;
                }
            }
            pos = tail_start + 1;
            while pos < text.len() && !text.is_char_boundary(pos) {
                pos += 1;
            }
        }
        false
    }

    fn scan_joined_fast(&mut self, text: &str, pending: &[PendingHyphen], extra: &[&str]) -> bool {
        if self.joined_map.len() > 4
            || !self.joined_map.keys().all(|key| {
                key.chars().next().is_some_and(|first| {
                    let tail = &key[first.len_utf8()..];
                    tail.len() >= 3 && !tail.contains('-') && first.to_lowercase().count() == 1
                })
            })
        {
            return false;
        }
        for (key, ids) in &self.joined_map {
            let mut found = !text.is_empty() && Self::find_joined_in(key, text, pending);
            if !found {
                let mut budget = MAX_EXTRA_EVIDENCE_BYTES;
                for &ex in extra {
                    if !ex.is_empty() && Self::find_joined_in(key, ex, &[]) {
                        found = true;
                        break;
                    }
                    budget = budget.saturating_sub(ex.len());
                    if budget == 0 {
                        break;
                    }
                }
            }
            if found {
                for &id in ids {
                    self.candidates[id as usize].joined_seen = true;
                }
            }
        }
        true
    }

    fn scan_joined_linear(&mut self, text: &str) {
        if self.unresolved_joined == 0 {
            return;
        }
        for raw in text.split(|c: char| !(c.is_alphanumeric() || is_hard_hyphen(c))) {
            let tok = raw.trim_matches(is_hard_hyphen);
            if tok.is_empty() || (self.joined_len_mask & (1u64 << tok.len().min(63))) == 0 {
                continue;
            }
            lookup_normalized(tok, |key| {
                if let Some(ids) = self.joined_map.get(key) {
                    for &id in ids {
                        let c = &mut self.candidates[id as usize];
                        if !c.joined_seen {
                            c.joined_seen = true;
                            self.unresolved_joined -= 1;
                        }
                    }
                }
            });
            if self.unresolved_joined == 0 {
                return;
            }
        }
    }

    fn resolve(&mut self, output: &str, pending: &[PendingHyphen], extra: &[&str]) {
        if self.unresolved_hyphens > 0 {
            self.scan_hyphens(output, pending);
            let mut budget = MAX_EXTRA_EVIDENCE_BYTES;
            for &ex in extra {
                if self.unresolved_hyphens == 0 || budget == 0 {
                    break;
                }
                self.scan_hyphens(ex, &[]);
                budget = budget.saturating_sub(ex.len());
            }
        }
        for id in 0..self.candidates.len() {
            let c = &self.candidates[id];
            if !c.fallback_join || c.hyphenated_seen {
                let key = c.joined_key.clone();
                Self::record_len(&mut self.joined_len_mask, &key);
                self.joined_map.entry(key).or_default().push(id as u32);
                self.unresolved_joined += 1;
            }
        }
        if self.unresolved_joined == 0 || self.scan_joined_fast(output, pending, extra) {
            return;
        }
        if !output.is_empty() {
            let mut cursor = 0usize;
            for item in pending {
                if self.unresolved_joined == 0 {
                    return;
                }
                if item.word_start > cursor {
                    self.scan_joined_linear(&output[cursor..item.word_start]);
                }
                cursor = cursor.max(item.word_end);
            }
            if cursor < output.len() {
                self.scan_joined_linear(&output[cursor..]);
            }
        }
        let mut budget = MAX_EXTRA_EVIDENCE_BYTES;
        for &ex in extra {
            if self.unresolved_joined == 0 || budget == 0 {
                break;
            }
            self.scan_joined_linear(ex);
            budget = budget.saturating_sub(ex.len());
        }
    }

    fn should_join(&self, id: u32) -> bool {
        let c = &self.candidates[id as usize];
        c.joined_seen || (!c.hyphenated_seen && c.fallback_join)
    }
}

/// Resolves all deferred line-end hard hyphens in `output` in place, using `output`
/// (excluding pending spans themselves) plus any already-extracted `extra_evidence`.
pub(crate) fn resolve_in_place(
    output: &mut String,
    pending: &[PendingHyphen],
    extra_evidence: &[&str],
) {
    if pending.is_empty() {
        return;
    }
    let mut resolver = Resolver::default();
    let mut dedup: FastMap<(&str, &str), u32> = FastMap::default();
    let mut ids = Vec::with_capacity(pending.len());
    for item in pending {
        let left = &output[item.word_start..item.hyphen_byte];
        let right = &output[item.hyphen_byte + usize::from(item.hyphen_len)..item.word_end];
        let id = *dedup
            .entry((left, right))
            .or_insert_with(|| resolver.insert(left, right));
        ids.push(id);
    }
    drop(dedup);
    resolver.resolve(output, pending, extra_evidence);

    let Some(first_idx) = ids.iter().position(|&id| resolver.should_join(id)) else {
        return;
    };
    let mut write = pending[first_idx].hyphen_byte;
    let mut read = write + usize::from(pending[first_idx].hyphen_len);
    debug_assert!(output.is_char_boundary(write) && output.is_char_boundary(read));
    // SAFETY: every dropped range `[hyphen_byte..hyphen_byte + hyphen_len)` is a
    // single `-` or `U+2010` character at valid UTF-8 boundaries in ascending order.
    let bytes = unsafe { output.as_mut_vec() };
    for (item, &id) in pending[first_idx + 1..].iter().zip(&ids[first_idx + 1..]) {
        if !resolver.should_join(id) {
            continue;
        }
        let start = item.hyphen_byte;
        if start > read {
            bytes.copy_within(read..start, write);
            write += start - read;
        }
        read = start + usize::from(item.hyphen_len);
    }
    if read < bytes.len() {
        let tail = bytes.len() - read;
        bytes.copy_within(read.., write);
        write += tail;
    }
    bytes.truncate(write);
}

/// Decides how to join two adjacent lines using already-available `evidence`.
pub(crate) fn decide_pair(left: &str, right: &str, evidence: &[&str]) -> LineJoin {
    let (left_t, right_t) = (left.trim_end(), right.trim_start());
    match classify_stream(left_t, right_t) {
        StreamStep::JoinNow { .. } => LineJoin::Join,
        StreamStep::KeepHyphenNow => LineJoin::KeepHyphen,
        StreamStep::Space => LineJoin::Space,
        StreamStep::DeferHardHyphen {
            left_start,
            hyphen_len,
            right_end,
        } => {
            let before = &left_t[..left_t.len() - usize::from(hyphen_len)];
            let (l, r) = (&before[left_start..], &right_t[..right_end]);
            let join = if evidence.is_empty() {
                fallback_join(l, r)
            } else {
                let mut resolver = Resolver::default();
                let id = resolver.insert(l, r);
                resolver.resolve("", &[], evidence);
                resolver.should_join(id)
            };
            if join {
                LineJoin::Join
            } else {
                LineJoin::KeepHyphen
            }
        }
    }
}

/// Joins `left` and `right` (trimmed at the seam) using [`decide_pair`].
pub(crate) fn join_pair(left: &str, right: &str, evidence: &[&str]) -> String {
    let (left_t, right_t) = (left.trim_end(), right.trim_start());
    match decide_pair(left_t, right_t, evidence) {
        LineJoin::Join => format!(
            "{}{}",
            &left_t[..left_t.len() - left_t.chars().next_back().map_or(0, char::len_utf8)],
            right_t
        ),
        LineJoin::KeepHyphen => format!("{left_t}{right_t}"),
        LineJoin::Space => format!("{left_t} {right_t}"),
    }
}

/// Resolves `search::text::BROKEN_LINE` (`\u{00ad}`) placeholders produced by
/// `search::text::page_text` for born-digital catalog/Word export using the same
/// hyphen rule and any already-read `extra_evidence` pages.
pub(crate) fn resolve_broken_lines(text: &str, extra_evidence: &[&str]) -> String {
    let marker = crate::search::text::BROKEN_LINE;
    if !text.contains(marker) {
        return text.to_owned();
    }
    let mut output = String::with_capacity(text.len());
    let mut pending = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find(marker) {
        output.push_str(&rest[..pos]);
        let after = &rest[pos + marker.len_utf8()..];
        let hyphen_byte = output.len();
        output.push('-');
        if let (Some((word_start, ld)), Some((right_end, rd))) = (
            left_word_scan(&output[..hyphen_byte]),
            right_word_scan(after),
        ) && !ld
            && !rd
        {
            pending.push(PendingHyphen {
                word_start,
                hyphen_byte,
                hyphen_len: 1,
                word_end: hyphen_byte + 1 + right_end,
            });
        }
        rest = after;
    }
    output.push_str(rest);
    resolve_in_place(&mut output, &pending, extra_evidence);
    output
}
