//! Bounded, strict `/ToUnicode` CMap lexer, parser, and O(log R) range table.
//!
//! Supports `begincodespacerange` (including missing, mixed-width, or malformed
//! codespace entries that PDF.js ignores for `/ToUnicode`), `beginbfchar`,
//! `beginbfrange` (compact linear ranges stored in O(1) memory even for
//! `<0000> <FFFF> <0000>`, integer destinations, and `[...]` array form),
//! `begincidchar` / `begincidrange`, `beginnotdefchar` / `beginnotdefrange`,
//! `/Identity-H` and `/Identity-V` `usecmap`, `%` comments, literal strings,
//! odd-nibble/odd-byte hex strings, multi-codepoint ligatures, astral UTF-16
//! surrogate pairs, and strict later-rule override precedence.
//!
//! Invalid destinations (empty `<>`, unpaired UTF-16 surrogates, or overflowing
//! `bfrange` tails) are recorded as unmapped overrides instead of rejecting the
//! entire CMap, so unused corrupt entries do not poison valid glyphs while any
//! drawn invalid code still fails closed on lookup.
//!
//! Overlapping linear ranges are flattened into sorted pairwise-disjoint
//! segments so repeated/overlapping ranges cannot cause quadratic lookup cost.

use std::borrow::Cow;
use std::collections::HashMap;

use super::{Decline, MAX_CMAP_BYTES, MAX_CMAP_ENTRIES, MAX_CMAP_RANGES, MAX_CMAP_TOKENS};

#[derive(Clone, Debug)]
enum LinearRangeTarget {
    /// UTF-16 sequence whose final code unit increments by `code - lo`.
    Utf16 {
        prefix_units: Vec<u16>,
        last_unit: u16,
    },
    /// Unicode scalar sequence (`begincidrange` / integer `beginbfrange`).
    Codepoint(u32),
    /// Explicitly unmapped/invalid range (overflowing tail or empty `<>` dst)
    /// that still overrides earlier rules and fails closed on lookup.
    Invalid,
}

#[derive(Clone, Debug)]
struct LinearBfRange {
    seq: u32,
    lo: u32,
    hi: u32,
    target: LinearRangeTarget,
}

impl LinearBfRange {
    fn decode(&self, code: u32) -> Option<String> {
        let offset = code.checked_sub(self.lo)?;
        match &self.target {
            LinearRangeTarget::Utf16 {
                prefix_units,
                last_unit,
            } => {
                let offset = u16::try_from(offset).ok()?;
                let unit = last_unit.checked_add(offset)?;
                let mut units = Vec::with_capacity(prefix_units.len() + 1);
                units.extend_from_slice(prefix_units);
                units.push(unit);
                char::decode_utf16(units).map(Result::ok).collect()
            }
            LinearRangeTarget::Codepoint(start_cp) => {
                let cp = start_cp.checked_add(offset)?;
                char::from_u32(cp).map(|ch| ch.to_string())
            }
            LinearRangeTarget::Invalid => None,
        }
    }

    fn shifted(&self, new_lo: u32) -> Self {
        let shift = new_lo - self.lo;
        let target = match &self.target {
            LinearRangeTarget::Utf16 {
                prefix_units,
                last_unit,
            } => match u16::try_from(shift)
                .ok()
                .and_then(|s| last_unit.checked_add(s))
            {
                Some(new_last_unit) => LinearRangeTarget::Utf16 {
                    prefix_units: prefix_units.clone(),
                    last_unit: new_last_unit,
                },
                None => LinearRangeTarget::Invalid,
            },
            LinearRangeTarget::Codepoint(start_cp) => match start_cp.checked_add(shift) {
                Some(new_cp) if new_cp <= char::MAX as u32 => LinearRangeTarget::Codepoint(new_cp),
                _ => LinearRangeTarget::Invalid,
            },
            LinearRangeTarget::Invalid => LinearRangeTarget::Invalid,
        };
        Self {
            seq: self.seq,
            lo: new_lo,
            hi: self.hi,
            target,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct ToUnicodeCMap {
    /// Explicit single-code mappings (`bfchar`, `cidchar`, and `bfrange` array
    /// entries) keyed by 1..=4-byte big-endian character code with precedence
    /// seq. `None` records an invalid/empty override that shadows earlier
    /// definitions and fails closed if drawn.
    singles: HashMap<u32, (u32, Option<String>)>,
    /// Sorted, pairwise-disjoint linear `bfrange`/`cidrange` segments for O(log R) lookup.
    ranges: Vec<LinearBfRange>,
    /// True when the CMap inherits `/Identity-H` or `/Identity-V` directly or
    /// via `usecmap`.
    identity_fallback: bool,
}

impl ToUnicodeCMap {
    pub(super) fn empty() -> Self {
        Self {
            singles: HashMap::new(),
            ranges: Vec::new(),
            identity_fallback: false,
        }
    }

    pub(super) fn identity() -> Self {
        Self {
            singles: HashMap::new(),
            ranges: Vec::new(),
            identity_fallback: true,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        !self.identity_fallback && self.singles.is_empty() && self.ranges.is_empty()
    }

    pub(super) fn lookup(&self, code: u32) -> Option<Cow<'_, str>> {
        self.lookup_or_else(code, || None)
    }

    /// Only an absent mapping may use a simple font's encoding. An invalid
    /// mapping explicitly shadows all earlier definitions, including the base.
    pub(super) fn lookup_or_else<'a>(
        &'a self,
        code: u32,
        fallback: impl FnOnce() -> Option<Cow<'a, str>>,
    ) -> Option<Cow<'a, str>> {
        let single = self.singles.get(&code);
        let single_seq = single.map(|(seq, _)| *seq);

        let idx = self.ranges.partition_point(|range| range.hi < code);
        if let Some(range) = self.ranges.get(idx) {
            if code >= range.lo && code <= range.hi && single_seq.is_none_or(|seq| range.seq >= seq)
            {
                return range.decode(code).map(Cow::Owned);
            }
        }
        if let Some((_, text)) = single {
            return text.as_deref().map(Cow::Borrowed);
        }
        if self.identity_fallback {
            // Identity-H / Identity-V fallback covers only 16-bit codes
            // (matching PDF.js `IdentityToUnicodeMap(0, 0xffff)`). Never treat
            // 3- or 4-byte character codes as raw Unicode scalars.
            return u16::try_from(code)
                .ok()
                .and_then(|c| char::from_u32(u32::from(c)))
                .map(|ch| Cow::Owned(ch.to_string()));
        }
        fallback()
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
            target: first.target.clone(),
        });
    }

    // Right remnant of the last overlapping segment (if it extends past incoming.hi).
    let last = &ranges[end - 1];
    let right_remnant = (last.hi > incoming.hi).then(|| last.shifted(incoming.hi + 1));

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

fn insert_utf16_range(
    ranges: &mut Vec<LinearBfRange>,
    seq: u32,
    lo: u32,
    hi: u32,
    dst_bytes: &[u8],
    max_segments: usize,
) -> Result<(), Decline> {
    let Some(mut units) = decode_cmap_dst_units(dst_bytes) else {
        return insert_disjoint_range(
            ranges,
            LinearBfRange {
                seq,
                lo,
                hi,
                target: LinearRangeTarget::Invalid,
            },
            max_segments,
        );
    };
    let Some(last_unit) = units.pop() else {
        return insert_disjoint_range(
            ranges,
            LinearBfRange {
                seq,
                lo,
                hi,
                target: LinearRangeTarget::Invalid,
            },
            max_segments,
        );
    };
    let span = hi - lo;
    let max_valid_span = u32::from(u16::MAX - last_unit);
    if span <= max_valid_span {
        return insert_disjoint_range(
            ranges,
            LinearBfRange {
                seq,
                lo,
                hi,
                target: LinearRangeTarget::Utf16 {
                    prefix_units: units,
                    last_unit,
                },
            },
            max_segments,
        );
    }
    let valid_hi = lo + max_valid_span;
    insert_disjoint_range(
        ranges,
        LinearBfRange {
            seq,
            lo,
            hi: valid_hi,
            target: LinearRangeTarget::Utf16 {
                prefix_units: units,
                last_unit,
            },
        },
        max_segments,
    )?;
    insert_disjoint_range(
        ranges,
        LinearBfRange {
            seq,
            lo: valid_hi + 1,
            hi,
            target: LinearRangeTarget::Invalid,
        },
        max_segments,
    )
}

fn insert_codepoint_range(
    ranges: &mut Vec<LinearBfRange>,
    seq: u32,
    lo: u32,
    hi: u32,
    start_cp: u32,
    max_segments: usize,
) -> Result<(), Decline> {
    let target = if start_cp <= char::MAX as u32 {
        LinearRangeTarget::Codepoint(start_cp)
    } else {
        LinearRangeTarget::Invalid
    };
    insert_disjoint_range(
        ranges,
        LinearBfRange {
            seq,
            lo,
            hi,
            target,
        },
        max_segments,
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CMapToken {
    Bytes(Vec<u8>),
    LBracket,
    RBracket,
    Name(Vec<u8>),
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
                        // ISO 32000-1 §7.3.4.3 and PDF.js pad odd hex strings with a trailing 0.
                        if nibbles.len() % 2 != 0 {
                            nibbles.push(0);
                        }
                        let mut out = Vec::with_capacity(nibbles.len() / 2);
                        for pair in nibbles.chunks_exact(2) {
                            out.push((pair[0] << 4) | pair[1]);
                        }
                        return Ok(Some(CMapToken::Bytes(out)));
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
            b'{' | b'}' => {
                self.pos += 1;
                Ok(Some(CMapToken::Other))
            }
            b'(' => {
                self.pos += 1;
                let mut depth = 1usize;
                let mut out = Vec::new();
                while self.pos < self.bytes.len() && depth > 0 {
                    let c = self.bytes[self.pos];
                    self.pos += 1;
                    match c {
                        b'\\' => {
                            let Some(&esc) = self.bytes.get(self.pos) else {
                                return Err(Decline::MalformedToUnicodeCMap);
                            };
                            self.pos += 1;
                            match esc {
                                b'n' => out.push(b'\n'),
                                b'r' => out.push(b'\r'),
                                b't' => out.push(b'\t'),
                                b'b' => out.push(0x08),
                                b'f' => out.push(0x0C),
                                b'(' | b')' | b'\\' => out.push(esc),
                                b'\r' => {
                                    if self.bytes.get(self.pos) == Some(&b'\n') {
                                        self.pos += 1;
                                    }
                                }
                                b'\n' => {}
                                b'0'..=b'7' => {
                                    let mut val = u16::from(esc - b'0');
                                    for _ in 0..2 {
                                        if let Some(&d @ b'0'..=b'7') = self.bytes.get(self.pos) {
                                            self.pos += 1;
                                            val = val * 8 + u16::from(d - b'0');
                                        } else {
                                            break;
                                        }
                                    }
                                    out.push((val & 0xFF) as u8);
                                }
                                other => out.push(other),
                            }
                        }
                        b'(' => {
                            depth += 1;
                            out.push(b'(');
                        }
                        b')' => {
                            depth -= 1;
                            if depth > 0 {
                                out.push(b')');
                            }
                        }
                        b'\r' => {
                            if self.bytes.get(self.pos) == Some(&b'\n') {
                                self.pos += 1;
                            }
                            out.push(b'\n');
                        }
                        other => out.push(other),
                    }
                }
                if depth != 0 {
                    return Err(Decline::MalformedToUnicodeCMap);
                }
                Ok(Some(CMapToken::Bytes(out)))
            }
            b'/' => {
                self.pos += 1;
                let start = self.pos;
                while self.pos < self.bytes.len() && !is_cmap_delim(self.bytes[self.pos]) {
                    self.pos += 1;
                }
                Ok(Some(CMapToken::Name(self.bytes[start..self.pos].to_vec())))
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
            | b'{'
            | b'}'
            | b'('
            | b')'
            | b'/'
            | b'%'
    )
}

fn cmap_code_from_bytes(bytes: &[u8]) -> Result<u32, Decline> {
    if bytes.is_empty() || bytes.len() > 4 {
        return Err(Decline::MalformedToUnicodeCMap);
    }
    let mut val = 0u32;
    for &b in bytes {
        val = (val << 8) | u32::from(b);
    }
    Ok(val)
}

fn parse_u32_word(word: &[u8]) -> Option<u32> {
    std::str::from_utf8(word).ok()?.parse::<u32>().ok()
}

fn decode_cmap_dst_units(bytes: &[u8]) -> Option<Vec<u16>> {
    if bytes.is_empty() {
        return None;
    }
    // Match PDF.js `readToUnicode`: odd byte length prepends a leading 0x00 byte.
    let mut units = Vec::with_capacity(bytes.len().div_ceil(2));
    let mut idx = 0;
    if !bytes.len().is_multiple_of(2) {
        units.push(u16::from(bytes[0]));
        idx = 1;
    }
    for pair in bytes[idx..].chunks_exact(2) {
        units.push(u16::from_be_bytes([pair[0], pair[1]]));
    }
    Some(units)
}

fn decode_cmap_dst_string(bytes: &[u8]) -> Option<String> {
    let units = decode_cmap_dst_units(bytes)?;
    char::decode_utf16(units).map(Result::ok).collect()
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
    _expected_code_len: u8,
    max_bytes: usize,
    max_tokens: usize,
    max_entries: usize,
    max_ranges: usize,
) -> Result<ToUnicodeCMap, Decline> {
    if bytes.len() > max_bytes {
        return Err(Decline::BudgetExceeded);
    }
    let mut lexer = CMapLexer::new(bytes, max_tokens);
    let mut singles = HashMap::<u32, (u32, Option<String>)>::new();
    let mut ranges = Vec::<LinearBfRange>::new();
    let mut seq: u32 = 0;
    let mut entry_count: usize = 0;
    let mut range_count: usize = 0;
    let mut saw_cmap_structure = false;
    let mut identity_fallback = false;
    let mut prev_name: Option<Vec<u8>> = None;
    let max_segments = max_ranges.saturating_mul(2).max(1);

    while let Some(token) = lexer.next_token()? {
        let word = match token {
            CMapToken::Name(name) => {
                prev_name = Some(name);
                continue;
            }
            CMapToken::Word(word) => word,
            _ => {
                prev_name = None;
                continue;
            }
        };
        let last_name = prev_name.take();
        match word.as_slice() {
            b"begincmap" => {
                saw_cmap_structure = true;
            }
            b"endcmap" => {
                saw_cmap_structure = true;
                break;
            }
            b"usecmap" => {
                if matches!(last_name.as_deref(), Some(b"Identity-H" | b"Identity-V")) {
                    identity_fallback = true;
                    saw_cmap_structure = true;
                } else {
                    return Err(Decline::MalformedToUnicodeCMap);
                }
            }
            b"begincodespacerange" => {
                // `/ToUnicode` maps already-delimited character codes; like PDF.js
                // `readToUnicode`, tolerate missing/mixed/reversed codespace bounds
                // as long as the block is properly bounded and terminated.
                saw_cmap_structure = true;
                loop {
                    let tok = lexer.next_token()?.ok_or(Decline::MalformedToUnicodeCMap)?;
                    if matches!(&tok, CMapToken::Word(w) if w == b"endcodespacerange") {
                        break;
                    }
                }
            }
            b"beginnotdefchar" => {
                saw_cmap_structure = true;
                loop {
                    let tok = lexer.next_token()?.ok_or(Decline::MalformedToUnicodeCMap)?;
                    if matches!(&tok, CMapToken::Word(w) if w == b"endnotdefchar") {
                        break;
                    }
                }
            }
            b"beginnotdefrange" => {
                saw_cmap_structure = true;
                loop {
                    let tok = lexer.next_token()?.ok_or(Decline::MalformedToUnicodeCMap)?;
                    if matches!(&tok, CMapToken::Word(w) if w == b"endnotdefrange") {
                        break;
                    }
                }
            }
            b"beginbfchar" => {
                saw_cmap_structure = true;
                loop {
                    let first = lexer.next_token()?.ok_or(Decline::MalformedToUnicodeCMap)?;
                    if matches!(&first, CMapToken::Word(w) if w == b"endbfchar") {
                        break;
                    }
                    let CMapToken::Bytes(src_bytes) = first else {
                        return Err(Decline::MalformedToUnicodeCMap);
                    };
                    let Some(CMapToken::Bytes(dst_bytes)) = lexer.next_token()? else {
                        return Err(Decline::MalformedToUnicodeCMap);
                    };
                    entry_count += 1;
                    if entry_count > max_entries {
                        return Err(Decline::BudgetExceeded);
                    }
                    let src = cmap_code_from_bytes(&src_bytes)?;
                    let text = decode_cmap_dst_string(&dst_bytes);
                    seq = seq.saturating_add(1);
                    singles.insert(src, (seq, text));
                }
            }
            b"begincidchar" => {
                saw_cmap_structure = true;
                loop {
                    let first = lexer.next_token()?.ok_or(Decline::MalformedToUnicodeCMap)?;
                    if matches!(&first, CMapToken::Word(w) if w == b"endcidchar") {
                        break;
                    }
                    let CMapToken::Bytes(src_bytes) = first else {
                        return Err(Decline::MalformedToUnicodeCMap);
                    };
                    let Some(CMapToken::Word(cp_word)) = lexer.next_token()? else {
                        return Err(Decline::MalformedToUnicodeCMap);
                    };
                    let cp = parse_u32_word(&cp_word).ok_or(Decline::MalformedToUnicodeCMap)?;
                    entry_count += 1;
                    if entry_count > max_entries {
                        return Err(Decline::BudgetExceeded);
                    }
                    let src = cmap_code_from_bytes(&src_bytes)?;
                    let text = char::from_u32(cp).map(|ch| ch.to_string());
                    seq = seq.saturating_add(1);
                    singles.insert(src, (seq, text));
                }
            }
            b"beginbfrange" => {
                saw_cmap_structure = true;
                loop {
                    let first = lexer.next_token()?.ok_or(Decline::MalformedToUnicodeCMap)?;
                    if matches!(&first, CMapToken::Word(w) if w == b"endbfrange") {
                        break;
                    }
                    let CMapToken::Bytes(lo_bytes) = first else {
                        return Err(Decline::MalformedToUnicodeCMap);
                    };
                    let Some(CMapToken::Bytes(hi_bytes)) = lexer.next_token()? else {
                        return Err(Decline::MalformedToUnicodeCMap);
                    };
                    let lo_u32 = cmap_code_from_bytes(&lo_bytes)?;
                    let hi_u32 = cmap_code_from_bytes(&hi_bytes)?;
                    match lexer.next_token()? {
                        Some(CMapToken::Bytes(dst_bytes)) => {
                            entry_count += 1;
                            range_count += 1;
                            if entry_count > max_entries || range_count > max_ranges {
                                return Err(Decline::BudgetExceeded);
                            }
                            if lo_u32 <= hi_u32 {
                                seq = seq.saturating_add(1);
                                insert_utf16_range(
                                    &mut ranges,
                                    seq,
                                    lo_u32,
                                    hi_u32,
                                    &dst_bytes,
                                    max_segments,
                                )?;
                            }
                        }
                        Some(CMapToken::Word(cp_word)) => {
                            let cp =
                                parse_u32_word(&cp_word).ok_or(Decline::MalformedToUnicodeCMap)?;
                            entry_count += 1;
                            range_count += 1;
                            if entry_count > max_entries || range_count > max_ranges {
                                return Err(Decline::BudgetExceeded);
                            }
                            if lo_u32 <= hi_u32 {
                                seq = seq.saturating_add(1);
                                insert_codepoint_range(
                                    &mut ranges,
                                    seq,
                                    lo_u32,
                                    hi_u32,
                                    cp,
                                    max_segments,
                                )?;
                            }
                        }
                        Some(CMapToken::LBracket) => {
                            let mut index = 0u32;
                            loop {
                                let item =
                                    lexer.next_token()?.ok_or(Decline::MalformedToUnicodeCMap)?;
                                match item {
                                    CMapToken::RBracket => break,
                                    CMapToken::Bytes(dst_bytes) => {
                                        entry_count += 1;
                                        if entry_count > max_entries {
                                            return Err(Decline::BudgetExceeded);
                                        }
                                        if lo_u32 <= hi_u32 {
                                            if let Some(code_u32) = lo_u32.checked_add(index) {
                                                if code_u32 <= hi_u32 {
                                                    let text = decode_cmap_dst_string(&dst_bytes);
                                                    seq = seq.saturating_add(1);
                                                    singles.insert(code_u32, (seq, text));
                                                }
                                            }
                                        }
                                        index = index.saturating_add(1);
                                    }
                                    CMapToken::Word(cp_word) => {
                                        let cp = parse_u32_word(&cp_word)
                                            .ok_or(Decline::MalformedToUnicodeCMap)?;
                                        entry_count += 1;
                                        if entry_count > max_entries {
                                            return Err(Decline::BudgetExceeded);
                                        }
                                        if lo_u32 <= hi_u32 {
                                            if let Some(code_u32) = lo_u32.checked_add(index) {
                                                if code_u32 <= hi_u32 {
                                                    let text =
                                                        char::from_u32(cp).map(|ch| ch.to_string());
                                                    seq = seq.saturating_add(1);
                                                    singles.insert(code_u32, (seq, text));
                                                }
                                            }
                                        }
                                        index = index.saturating_add(1);
                                    }
                                    _ => return Err(Decline::MalformedToUnicodeCMap),
                                }
                            }
                        }
                        _ => return Err(Decline::MalformedToUnicodeCMap),
                    }
                }
            }
            b"begincidrange" => {
                saw_cmap_structure = true;
                loop {
                    let first = lexer.next_token()?.ok_or(Decline::MalformedToUnicodeCMap)?;
                    if matches!(&first, CMapToken::Word(w) if w == b"endcidrange") {
                        break;
                    }
                    let CMapToken::Bytes(lo_bytes) = first else {
                        return Err(Decline::MalformedToUnicodeCMap);
                    };
                    let Some(CMapToken::Bytes(hi_bytes)) = lexer.next_token()? else {
                        return Err(Decline::MalformedToUnicodeCMap);
                    };
                    let Some(CMapToken::Word(cp_word)) = lexer.next_token()? else {
                        return Err(Decline::MalformedToUnicodeCMap);
                    };
                    let lo_u32 = cmap_code_from_bytes(&lo_bytes)?;
                    let hi_u32 = cmap_code_from_bytes(&hi_bytes)?;
                    let cp = parse_u32_word(&cp_word).ok_or(Decline::MalformedToUnicodeCMap)?;
                    entry_count += 1;
                    range_count += 1;
                    if entry_count > max_entries || range_count > max_ranges {
                        return Err(Decline::BudgetExceeded);
                    }
                    if lo_u32 <= hi_u32 {
                        seq = seq.saturating_add(1);
                        insert_codepoint_range(&mut ranges, seq, lo_u32, hi_u32, cp, max_segments)?;
                    }
                }
            }
            _ => {}
        }
    }

    if !saw_cmap_structure {
        if lexer.tokens_emitted == 0 {
            return Ok(ToUnicodeCMap::empty());
        }
        return Err(Decline::MalformedToUnicodeCMap);
    }

    Ok(ToUnicodeCMap {
        singles,
        ranges,
        identity_fallback,
    })
}
