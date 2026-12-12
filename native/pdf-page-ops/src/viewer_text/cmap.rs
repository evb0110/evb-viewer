//! Bounded, strict `/ToUnicode` CMap lexer, parser, and O(log R) range table.
//!
//! Supports `begincodespacerange`, `beginbfchar`, and `beginbfrange` (both
//! compact linear ranges stored in O(1) memory even for `<0000> <FFFF> <0000>`,
//! and multi-line `[...]` array form), `%` comments, multi-codepoint ligatures,
//! astral UTF-16 surrogate pairs, and strict later-rule override precedence.
//!
//! Overlapping linear ranges are flattened into sorted pairwise-disjoint
//! segments so repeated/overlapping ranges cannot cause quadratic lookup cost.

use std::borrow::Cow;
use std::collections::HashMap;

use super::{Decline, MAX_CMAP_BYTES, MAX_CMAP_ENTRIES, MAX_CMAP_RANGES, MAX_CMAP_TOKENS};

#[derive(Clone, Debug)]
struct LinearBfRange {
    seq: u32,
    lo: u16,
    hi: u16,
    prefix_units: Vec<u16>,
    last_unit: u16,
}

#[derive(Clone, Debug)]
pub(super) struct ToUnicodeCMap {
    /// Explicit single-code mappings (`bfchar` and `bfrange` array entries) with precedence seq.
    singles: HashMap<u16, (u32, String)>,
    /// Sorted, pairwise-disjoint linear `bfrange` segments for O(log R) lookup.
    ranges: Vec<LinearBfRange>,
}

impl ToUnicodeCMap {
    pub(super) fn lookup(&self, code: u16) -> Option<Cow<'_, str>> {
        let single = self.singles.get(&code);
        let single_seq = single.map(|(seq, _)| *seq);

        let idx = self.ranges.partition_point(|range| range.hi < code);
        if let Some(range) = self.ranges.get(idx) {
            if code >= range.lo && code <= range.hi && single_seq.is_none_or(|seq| range.seq >= seq)
            {
                let offset = code - range.lo;
                let unit = range.last_unit.checked_add(offset)?;
                let mut units = Vec::with_capacity(range.prefix_units.len() + 1);
                units.extend_from_slice(&range.prefix_units);
                units.push(unit);
                let decoded: Option<String> = char::decode_utf16(units).map(Result::ok).collect();
                return decoded.map(Cow::Owned);
            }
        }
        single.map(|(_, text)| Cow::Borrowed(text.as_str()))
    }
}

/// Inserts a newer `LinearBfRange` into a sorted, pairwise-disjoint segment list,
/// splitting or evicting any overlapped portions of earlier segments so later
/// CMap definitions always win while keeping lookups O(log R).
fn insert_disjoint_range(
    ranges: &mut Vec<LinearBfRange>,
    incoming: LinearBfRange,
    max_segments: usize,
) -> Result<(), Decline> {
    let start = ranges.partition_point(|r| r.hi < incoming.lo);
    if start == ranges.len() || ranges[start].lo > incoming.hi {
        if ranges.len() >= max_segments {
            return Err(Decline::BudgetExceeded);
        }
        ranges.insert(start, incoming);
        return Ok(());
    }

    let mut end = start;
    while end < ranges.len() && ranges[end].lo <= incoming.hi {
        end += 1;
    }

    let mut replacement = Vec::with_capacity(3);
    // Left remnant of the first overlapping segment (if it extends below incoming.lo).
    let first = &ranges[start];
    if first.lo < incoming.lo {
        replacement.push(LinearBfRange {
            seq: first.seq,
            lo: first.lo,
            hi: incoming.lo - 1,
            prefix_units: first.prefix_units.clone(),
            last_unit: first.last_unit,
        });
    }

    // Right remnant of the last overlapping segment (if it extends past incoming.hi).
    let last = &ranges[end - 1];
    let right_remnant = if last.hi > incoming.hi {
        let new_lo = incoming.hi + 1;
        let shift = new_lo - last.lo;
        let new_last_unit = last
            .last_unit
            .checked_add(shift)
            .ok_or(Decline::MalformedToUnicodeCMap)?;
        Some(LinearBfRange {
            seq: last.seq,
            lo: new_lo,
            hi: last.hi,
            prefix_units: last.prefix_units.clone(),
            last_unit: new_last_unit,
        })
    } else {
        None
    };

    replacement.push(incoming);
    if let Some(right) = right_remnant {
        replacement.push(right);
    }

    let new_len = ranges.len() - (end - start) + replacement.len();
    if new_len > max_segments {
        return Err(Decline::BudgetExceeded);
    }
    ranges.splice(start..end, replacement);
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CMapToken {
    Hex(Vec<u8>),
    LBracket,
    RBracket,
    Word(Vec<u8>),
    Other,
}

struct CMapLexer<'a> {
    bytes: &'a [u8],
    pos: usize,
    tokens_emitted: usize,
    max_tokens: usize,
}

impl<'a> CMapLexer<'a> {
    fn new(bytes: &'a [u8], max_tokens: usize) -> Self {
        Self {
            bytes,
            pos: 0,
            tokens_emitted: 0,
            max_tokens,
        }
    }

    fn skip_ws_and_comments(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x00 | 0x0C) {
                self.pos += 1;
            } else if b == b'%' {
                self.pos += 1;
                while self.pos < self.bytes.len() && !matches!(self.bytes[self.pos], b'\r' | b'\n')
                {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn next_token(&mut self) -> Result<Option<CMapToken>, Decline> {
        self.skip_ws_and_comments();
        if self.pos >= self.bytes.len() {
            return Ok(None);
        }
        self.tokens_emitted += 1;
        if self.tokens_emitted > self.max_tokens {
            return Err(Decline::BudgetExceeded);
        }
        let b = self.bytes[self.pos];
        match b {
            b'<' => {
                if self.bytes.get(self.pos + 1) == Some(&b'<') {
                    self.pos += 2;
                    return Ok(Some(CMapToken::Other));
                }
                self.pos += 1;
                let mut nibbles = Vec::new();
                while self.pos < self.bytes.len() {
                    let c = self.bytes[self.pos];
                    self.pos += 1;
                    if c == b'>' {
                        if nibbles.is_empty() || nibbles.len() % 2 != 0 {
                            return Err(Decline::MalformedToUnicodeCMap);
                        }
                        let mut out = Vec::with_capacity(nibbles.len() / 2);
                        for pair in nibbles.chunks_exact(2) {
                            out.push((pair[0] << 4) | pair[1]);
                        }
                        return Ok(Some(CMapToken::Hex(out)));
                    }
                    if matches!(c, b' ' | b'\t' | b'\r' | b'\n' | 0x00 | 0x0C) {
                        continue;
                    }
                    let digit = match c {
                        b'0'..=b'9' => c - b'0',
                        b'a'..=b'f' => c - b'a' + 10,
                        b'A'..=b'F' => c - b'A' + 10,
                        _ => return Err(Decline::MalformedToUnicodeCMap),
                    };
                    nibbles.push(digit);
                }
                Err(Decline::MalformedToUnicodeCMap)
            }
            b'>' => {
                if self.bytes.get(self.pos + 1) == Some(&b'>') {
                    self.pos += 2;
                    Ok(Some(CMapToken::Other))
                } else {
                    Err(Decline::MalformedToUnicodeCMap)
                }
            }
            b'[' => {
                self.pos += 1;
                Ok(Some(CMapToken::LBracket))
            }
            b']' => {
                self.pos += 1;
                Ok(Some(CMapToken::RBracket))
            }
            b'(' => {
                self.pos += 1;
                let mut depth = 1usize;
                while self.pos < self.bytes.len() && depth > 0 {
                    match self.bytes[self.pos] {
                        b'\\' => self.pos = (self.pos + 2).min(self.bytes.len()),
                        b'(' => {
                            depth += 1;
                            self.pos += 1;
                        }
                        b')' => {
                            depth -= 1;
                            self.pos += 1;
                        }
                        _ => self.pos += 1,
                    }
                }
                if depth != 0 {
                    return Err(Decline::MalformedToUnicodeCMap);
                }
                Ok(Some(CMapToken::Other))
            }
            b'/' => {
                self.pos += 1;
                while self.pos < self.bytes.len() && !is_cmap_delim(self.bytes[self.pos]) {
                    self.pos += 1;
                }
                Ok(Some(CMapToken::Other))
            }
            _ => {
                let start = self.pos;
                while self.pos < self.bytes.len() && !is_cmap_delim(self.bytes[self.pos]) {
                    self.pos += 1;
                }
                if self.pos == start {
                    return Err(Decline::MalformedToUnicodeCMap);
                }
                Ok(Some(CMapToken::Word(self.bytes[start..self.pos].to_vec())))
            }
        }
    }
}

fn is_cmap_delim(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t'
            | b'\r'
            | b'\n'
            | 0x00
            | 0x0C
            | b'<'
            | b'>'
            | b'['
            | b']'
            | b'('
            | b')'
            | b'/'
            | b'%'
    )
}

fn cmap_code_from_bytes(bytes: &[u8], expected_len: u8) -> Result<u16, Decline> {
    if bytes.len() != usize::from(expected_len) {
        return Err(Decline::MalformedToUnicodeCMap);
    }
    Ok(match bytes {
        [b] => u16::from(*b),
        [hi, lo] => u16::from_be_bytes([*hi, *lo]),
        _ => return Err(Decline::MalformedToUnicodeCMap),
    })
}

fn decode_cmap_dst_units(bytes: &[u8]) -> Result<Vec<u16>, Decline> {
    if bytes.is_empty() {
        return Err(Decline::MalformedToUnicodeCMap);
    }
    if bytes.len() == 1 {
        return Ok(vec![u16::from(bytes[0])]);
    }
    if bytes.len() % 2 != 0 {
        return Err(Decline::MalformedToUnicodeCMap);
    }
    Ok(bytes
        .chunks_exact(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect())
}

fn decode_cmap_dst_string(bytes: &[u8]) -> Result<String, Decline> {
    let units = decode_cmap_dst_units(bytes)?;
    char::decode_utf16(units)
        .map(Result::ok)
        .collect::<Option<String>>()
        .ok_or(Decline::MalformedToUnicodeCMap)
}

pub(super) fn parse_to_unicode_cmap(
    bytes: &[u8],
    expected_code_len: u8,
) -> Result<ToUnicodeCMap, Decline> {
    parse_to_unicode_cmap_with_limits(
        bytes,
        expected_code_len,
        MAX_CMAP_BYTES,
        MAX_CMAP_TOKENS,
        MAX_CMAP_ENTRIES,
        MAX_CMAP_RANGES,
    )
}

pub(super) fn parse_to_unicode_cmap_with_limits(
    bytes: &[u8],
    expected_code_len: u8,
    max_bytes: usize,
    max_tokens: usize,
    max_entries: usize,
    max_ranges: usize,
) -> Result<ToUnicodeCMap, Decline> {
    if bytes.len() > max_bytes {
        return Err(Decline::BudgetExceeded);
    }
    let mut lexer = CMapLexer::new(bytes, max_tokens);
    let mut singles = HashMap::<u16, (u32, String)>::new();
    let mut ranges = Vec::<LinearBfRange>::new();
    let mut seq: u32 = 0;
    let mut entry_count: usize = 0;
    let mut range_count: usize = 0;
    let mut saw_codespace = false;
    let max_segments = max_ranges.saturating_mul(2).max(1);

    while let Some(token) = lexer.next_token()? {
        let CMapToken::Word(word) = token else {
            continue;
        };
        match word.as_slice() {
            b"usecmap" | b"begincidchar" | b"begincidrange" | b"beginnotdefchar"
            | b"beginnotdefrange" => {
                return Err(Decline::MalformedToUnicodeCMap);
            }
            b"begincodespacerange" => {
                saw_codespace = true;
                loop {
                    let first = lexer.next_token()?.ok_or(Decline::MalformedToUnicodeCMap)?;
                    if matches!(&first, CMapToken::Word(w) if w == b"endcodespacerange") {
                        break;
                    }
                    let CMapToken::Hex(lo_bytes) = first else {
                        return Err(Decline::MalformedToUnicodeCMap);
                    };
                    let Some(CMapToken::Hex(hi_bytes)) = lexer.next_token()? else {
                        return Err(Decline::MalformedToUnicodeCMap);
                    };
                    if lo_bytes.len() != hi_bytes.len()
                        || lo_bytes.len() != usize::from(expected_code_len)
                    {
                        return Err(Decline::MalformedToUnicodeCMap);
                    }
                    let lo = cmap_code_from_bytes(&lo_bytes, expected_code_len)?;
                    let hi = cmap_code_from_bytes(&hi_bytes, expected_code_len)?;
                    if lo > hi {
                        return Err(Decline::MalformedToUnicodeCMap);
                    }
                }
            }
            b"beginbfchar" => loop {
                let first = lexer.next_token()?.ok_or(Decline::MalformedToUnicodeCMap)?;
                if matches!(&first, CMapToken::Word(w) if w == b"endbfchar") {
                    break;
                }
                let CMapToken::Hex(src_bytes) = first else {
                    return Err(Decline::MalformedToUnicodeCMap);
                };
                let Some(CMapToken::Hex(dst_bytes)) = lexer.next_token()? else {
                    return Err(Decline::MalformedToUnicodeCMap);
                };
                entry_count += 1;
                if entry_count > max_entries {
                    return Err(Decline::BudgetExceeded);
                }
                let code = cmap_code_from_bytes(&src_bytes, expected_code_len)?;
                let text = decode_cmap_dst_string(&dst_bytes)?;
                seq = seq.saturating_add(1);
                singles.insert(code, (seq, text));
            },
            b"beginbfrange" => loop {
                let first = lexer.next_token()?.ok_or(Decline::MalformedToUnicodeCMap)?;
                if matches!(&first, CMapToken::Word(w) if w == b"endbfrange") {
                    break;
                }
                let CMapToken::Hex(lo_bytes) = first else {
                    return Err(Decline::MalformedToUnicodeCMap);
                };
                let Some(CMapToken::Hex(hi_bytes)) = lexer.next_token()? else {
                    return Err(Decline::MalformedToUnicodeCMap);
                };
                let lo = cmap_code_from_bytes(&lo_bytes, expected_code_len)?;
                let hi = cmap_code_from_bytes(&hi_bytes, expected_code_len)?;
                if lo > hi {
                    return Err(Decline::MalformedToUnicodeCMap);
                }
                match lexer.next_token()? {
                    Some(CMapToken::Hex(dst_bytes)) => {
                        entry_count += 1;
                        range_count += 1;
                        if entry_count > max_entries || range_count > max_ranges {
                            return Err(Decline::BudgetExceeded);
                        }
                        let mut units = decode_cmap_dst_units(&dst_bytes)?;
                        let last_unit = units.pop().ok_or(Decline::MalformedToUnicodeCMap)?;
                        let span = hi - lo;
                        if last_unit.checked_add(span).is_none() {
                            return Err(Decline::MalformedToUnicodeCMap);
                        }
                        seq = seq.saturating_add(1);
                        insert_disjoint_range(
                            &mut ranges,
                            LinearBfRange {
                                seq,
                                lo,
                                hi,
                                prefix_units: units,
                                last_unit,
                            },
                            max_segments,
                        )?;
                    }
                    Some(CMapToken::LBracket) => {
                        let expected_len = usize::from(hi - lo) + 1;
                        let mut index = 0usize;
                        loop {
                            let item =
                                lexer.next_token()?.ok_or(Decline::MalformedToUnicodeCMap)?;
                            match item {
                                CMapToken::RBracket => break,
                                CMapToken::Hex(dst_bytes) => {
                                    entry_count += 1;
                                    if entry_count > max_entries {
                                        return Err(Decline::BudgetExceeded);
                                    }
                                    if index < expected_len {
                                        let text = decode_cmap_dst_string(&dst_bytes)?;
                                        seq = seq.saturating_add(1);
                                        singles.insert(lo + index as u16, (seq, text));
                                    }
                                    index += 1;
                                }
                                _ => return Err(Decline::MalformedToUnicodeCMap),
                            }
                        }
                    }
                    _ => return Err(Decline::MalformedToUnicodeCMap),
                }
            },
            _ => {}
        }
    }

    if !saw_codespace && singles.is_empty() && ranges.is_empty() {
        return Err(Decline::MalformedToUnicodeCMap);
    }

    Ok(ToUnicodeCMap { singles, ranges })
}
