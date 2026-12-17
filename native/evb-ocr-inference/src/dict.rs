// Modified by EVB Viewer: added bounded system dictionary enumeration.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/dict/dawg.cpp, src/dict/dawg.h, src/dict/dict.cpp
//   (c) Copyright 1987, Hewlett-Packard Company.
//   (C) Copyright 2006, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Tesseract Dict (LSTM path only): SquishedDawg + user Tries (user_words / user_patterns)
//! + default_dawgs + def_letter_is_okay (including ProcessPatternEdges for the pattern dawg).
use crate::model::Unicharset;
use crate::reader::Reader;
use crate::trie::Trie;
use crate::unichar::UnicharsetExt;
use std::ops::Range;

pub const NO_EDGE: i64 = -1;
pub const PATTERN_UNICHAR_ID: i32 = 0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DawgType {
    Punctuation = 0,
    Word = 1,
    Number = 2,
    Pattern = 3,
}

// Permuter (ratngs.h)
pub const NO_PERM: u8 = 0;
pub const PUNC_PERM: u8 = 1;
pub const TOP_CHOICE_PERM: u8 = 2;
pub const NUMBER_PERM: u8 = 6;
pub const USER_PATTERN_PERM: u8 = 7;
pub const SYSTEM_DAWG_PERM: u8 = 8;
pub const DOC_DAWG_PERM: u8 = 9;
pub const USER_DAWG_PERM: u8 = 10;
pub const FREQ_DAWG_PERM: u8 = 11;
pub const COMPOUND_PERM: u8 = 12;

/// Dict::valid_word_permuter
pub fn valid_word_permuter(perm: u8, numbers_ok: bool) -> bool {
    matches!(
        perm,
        SYSTEM_DAWG_PERM
            | FREQ_DAWG_PERM
            | DOC_DAWG_PERM
            | USER_DAWG_PERM
            | USER_PATTERN_PERM
            | COMPOUND_PERM
    ) || (numbers_ok && perm == NUMBER_PERM)
}

/// Which system dawgs to load in Dict::LoadLSTM (`load_punc_dawg`, `load_system_dawg`,
/// `load_number_dawg`; all enabled by default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DawgSelection {
    pub punc: bool,
    pub system: bool,
    pub number: bool,
}
impl Default for DawgSelection {
    fn default() -> Self {
        DawgSelection {
            punc: true,
            system: true,
            number: true,
        }
    }
}

/// kDawgSuccessors (dawg.h)
const SUCCESSORS: [[bool; 4]; 4] = [
    [false, true, true, false],
    [true, false, false, false],
    [true, false, false, false],
    [false, false, false, false],
];

#[derive(Clone, Debug)]
pub struct SquishedDawg {
    pub ty: DawgType,
    pub perm: u8,
    edges: Vec<u64>,
    flag_start_bit: u32,
    next_node_start_bit: u32,
    letter_mask: u64,
    next_node_mask: u64,
    num_forward_edges_in_node0: i64,
}

/// `SquishedDawg::read_squished_dawg` error. `logged`: Tesseract prints this message with `tprintf`
/// (e.g. "Dawg edge 0 has out-of-bounds next_node"); the cases it does not print (short read) are informational only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DawgLoadError {
    pub msg: String,
    pub logged: bool,
}
impl DawgLoadError {
    fn logged(msg: String) -> Self {
        DawgLoadError { msg, logged: true }
    }
    fn silent(msg: String) -> Self {
        DawgLoadError { msg, logged: false }
    }
}

/// The coarse upper bound in Tesseract `read_squished_dawg` (against resource exhaustion).
const MAX_DAWG_EDGES: u32 = 50_000_000;

impl SquishedDawg {
    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    /// Depth-first dawg2wordlist order. Store one pending sibling per level,
    /// keeping byte offsets into a single UTF-8 prefix. A cyclic or overlarge
    /// dictionary invalidates the entire result.
    pub fn visit_words(&self, chars: &Unicharset, mut visit: impl FnMut(&str)) -> Option<()> {
        let mut stack = vec![(0_i64, 0_usize, 0_usize)];
        let mut word = String::new();
        let (mut visits, mut count) = (0, 0);
        while let Some((edge, len, depth)) = stack.pop() {
            visits += 1;
            if depth >= 256 || visits > 64_000_000 {
                return None;
            }
            if !self.last_edge(edge) {
                stack.push((edge + 1, len, depth));
            }
            if !self.forward_edge(edge) {
                continue;
            }
            word.truncate(len);
            word.push_str(chars.s.get(self.uid_rec(self.rec(edge)) as usize)?);
            if self.end_of_word(edge) {
                count += 1;
                if count > 2_000_000 {
                    return None;
                }
                visit(&word);
            }
            let next = self.next_node(edge);
            if next != 0 {
                stack.push((next, word.len(), depth + 1));
            }
        }
        Some(())
    }

    pub fn load(data: &[u8], ty: DawgType, perm: u8) -> Result<Self, String> {
        Self::load_checked(data, ty, perm).map_err(|e| e.msg)
    }

    /// `SquishedDawg::Load` → `read_squished_dawg`: the header and edge structure are verified in Tesseract's order and
    /// with its messages; on failure Tesseract skips that dawg (DawgLoader::Load `nullptr`).
    pub fn load_checked(data: &[u8], ty: DawgType, perm: u8) -> Result<Self, DawgLoadError> {
        let mut r = Reader::new(data);
        let silent = DawgLoadError::silent;
        let magic = i16::from_le_bytes(r.take(2).map_err(silent)?.try_into().unwrap());
        if magic != 42 {
            return Err(DawgLoadError::logged(format!(
                "Bad magic number on dawg: {magic} vs 42"
            )));
        }
        let us = r.u32().map_err(silent)?;
        if us == 0 || us > i32::MAX as u32 {
            return Err(DawgLoadError::logged(format!(
                "Bad dawg unicharset_size {us}"
            )));
        }
        let n = r.u32().map_err(silent)?;
        if n == 0 {
            return Err(DawgLoadError::logged("Empty dawg: num_edges is 0".into()));
        }
        if n > MAX_DAWG_EDGES {
            return Err(DawgLoadError::logged(format!(
                "Dawg num_edges {n} exceeds hard limit"
            )));
        }
        // The edge count in the header is checked against the remaining bytes (before allocating).
        if n as usize > (data.len() - r.pos) / 8 {
            return Err(DawgLoadError::logged(format!(
                "Dawg num_edges {n} exceeds remaining data"
            )));
        }
        let edges: Vec<u64> = r
            .take(n as usize * 8)
            .map_err(silent)?
            .chunks_exact(8)
            .map(|c| u64::from_le_bytes(c.try_into().unwrap()))
            .collect();
        // Dawg::init (CeilLog2 = bit length)
        let flag_start_bit = 32 - us.leading_zeros();
        let next_node_start_bit = flag_start_bit + 3;
        let letter_mask = !(!0u64 << flag_start_bit);
        let next_node_mask = !0u64 << (flag_start_bit + 3);
        let mut d = SquishedDawg {
            ty,
            perm,
            edges,
            flag_start_bit,
            next_node_start_bit,
            letter_mask,
            next_node_mask,
            num_forward_edges_in_node0: 0,
        };
        d.validate_edges()?;
        d.num_forward_edges_in_node0 = d.num_forward_edges(0);
        Ok(d)
    }

    /// Structure check at the end of `read_squished_dawg`: next_node values within bounds, forward edge
    /// arrays terminate with `last_edge`. One difference: Tesseract compares next_node after truncating it to `uint32_t`
    /// (values above 2^32 pass the check and are then read out of bounds, undefined behavior); here it is not truncated.
    fn validate_edges(&self) -> Result<(), DawgLoadError> {
        let n = self.edges.len();
        let bad = |next: i64| next != 0 && next as u64 >= n as u64;
        let mut i = 0usize;
        while i < n {
            if self.edges[i] == self.next_node_mask {
                i += 1;
                continue; // empty slot
            }
            if self.forward_edge(i as i64) {
                let mut j = i;
                let mut terminated = false;
                loop {
                    if bad(self.next_rec(self.edges[j])) {
                        return Err(DawgLoadError::logged(format!(
                            "Dawg edge {j} has out-of-bounds next_node"
                        )));
                    }
                    if self.last_edge(j as i64) {
                        terminated = true;
                        i = j;
                        break;
                    }
                    j += 1;
                    if j >= n {
                        break;
                    }
                }
                if !terminated {
                    return Err(DawgLoadError::logged(format!(
                        "Dawg forward edge run starting at {i} is not terminated"
                    )));
                }
            } else if bad(self.next_rec(self.edges[i])) {
                return Err(DawgLoadError::logged(format!(
                    "Dawg edge {i} has out-of-bounds next_node"
                )));
            }
            i += 1;
        }
        Ok(())
    }
    /// An out-of-bounds edge is read like an empty slot. After the load-time check it only happens in cases that
    /// are undefined behavior in Tesseract (e.g. next_node from an empty slot in the backward edge array); instead of a panic.
    #[inline]
    fn rec(&self, e: i64) -> u64 {
        self.edges
            .get(e as usize)
            .copied()
            .unwrap_or(self.next_node_mask)
    }
    #[inline]
    fn occupied(&self, e: i64) -> bool {
        self.rec(e) != self.next_node_mask
    }
    #[inline]
    fn last_edge(&self, e: i64) -> bool {
        self.rec(e) & (1 << self.flag_start_bit) != 0
    }
    #[inline]
    fn forward_edge(&self, e: i64) -> bool {
        self.occupied(e) && self.rec(e) & (2 << self.flag_start_bit) == 0
    }
    #[inline]
    fn eow_rec(&self, r: u64) -> bool {
        r & (4 << self.flag_start_bit) != 0
    }
    #[inline]
    fn uid_rec(&self, r: u64) -> i32 {
        (r & self.letter_mask) as i32
    }
    #[inline]
    fn next_rec(&self, r: u64) -> i64 {
        ((r & self.next_node_mask) >> self.next_node_start_bit) as i64
    }
    pub fn next_node(&self, e: i64) -> i64 {
        self.next_rec(self.rec(e))
    }
    pub fn end_of_word(&self, e: i64) -> bool {
        e >= 0 && self.eow_rec(self.rec(e))
    }

    fn num_forward_edges(&self, node: i64) -> i64 {
        let mut e = node;
        let mut n = 0;
        if self.forward_edge(e) {
            loop {
                n += 1;
                if self.last_edge(e) {
                    break;
                }
                e += 1;
                if e as usize >= self.edges.len() {
                    break;
                }
            }
        }
        n
    }

    pub fn edge_char_of(&self, node: i64, uid: i32, word_end: bool) -> i64 {
        if node == 0 {
            let (mut start, mut end) = (0i64, self.num_forward_edges_in_node0 - 1);
            while start <= end {
                let edge = (start + end) >> 1;
                let r = self.rec(edge);
                let (cu, ceow) = (self.uid_rec(r), self.eow_rec(r));
                // given_greater_than_edge_rec(NO_EDGE, word_end, uid, rec)
                let cmp = if uid == cu && (!word_end || word_end == ceow) {
                    0
                } else if uid > cu {
                    1
                } else {
                    // when uid == cu: next_node = NO_EDGE (-1) is never > curr_next_node; equality neither
                    -1
                };
                if cmp == 0 {
                    return edge;
                } else if cmp == 1 {
                    start = edge + 1;
                } else {
                    end = edge - 1;
                }
            }
        } else {
            let mut e = node;
            if e != NO_EDGE && self.occupied(e) {
                loop {
                    let r = self.rec(e);
                    if self.uid_rec(r) == uid && (!word_end || self.eow_rec(r)) {
                        return e;
                    }
                    if self.last_edge(e) {
                        break;
                    }
                    e += 1;
                    if e as usize >= self.edges.len() {
                        break;
                    }
                }
            }
        }
        NO_EDGE
    }
}

/// Dawg virtual interface: the SquishedDawg from the model or a Trie built at load time.
#[derive(Clone, Debug)]
pub enum Dawg {
    Squished(SquishedDawg),
    Trie(Trie),
}
impl Dawg {
    #[inline]
    pub fn ty(&self) -> DawgType {
        match self {
            Dawg::Squished(d) => d.ty,
            Dawg::Trie(t) => t.ty,
        }
    }
    #[inline]
    pub fn perm(&self) -> u8 {
        match self {
            Dawg::Squished(d) => d.perm,
            Dawg::Trie(t) => t.perm,
        }
    }
    #[inline]
    pub fn edge_char_of(&self, node: i64, uid: i32, word_end: bool) -> i64 {
        match self {
            Dawg::Squished(d) => d.edge_char_of(node, uid, word_end),
            Dawg::Trie(t) => t.edge_char_of(node, uid, word_end),
        }
    }
    #[inline]
    pub fn next_node(&self, e: i64) -> i64 {
        match self {
            Dawg::Squished(d) => d.next_node(e),
            Dawg::Trie(t) => t.next_node(e),
        }
    }
    #[inline]
    pub fn end_of_word(&self, e: i64) -> bool {
        match self {
            Dawg::Squished(d) => d.end_of_word(e),
            Dawg::Trie(t) => t.end_of_word(e),
        }
    }
    fn is_user(&self) -> bool {
        matches!(self, Dawg::Trie(_))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DawgPosition {
    pub dawg_ref: i64,
    pub punc_ref: i64,
    pub dawg_index: i8,
    pub punc_index: i8,
    pub back_to_punc: bool,
}
impl DawgPosition {
    fn new(dawg_index: i32, dawg_ref: i64, punc_index: i32, punc_ref: i64, back: bool) -> Self {
        Self {
            dawg_ref,
            punc_ref,
            dawg_index: dawg_index as i8,
            punc_index: punc_index as i8,
            back_to_punc: back,
        }
    }
}
/// DawgPositionVector::add_unique; only `v[start..]` (the output of this call) is searched.
#[inline]
fn add_unique(v: &mut Vec<DawgPosition>, start: usize, p: DawgPosition) {
    if !v[start..].contains(&p) {
        v.push(p);
    }
}

/// User dictionaries: the contents of Tesseract `user_words_file` / `user_patterns_file` (raw file bytes).
#[derive(Clone, Debug, Default)]
pub struct UserDicts {
    /// `user_words_file`: one word per line
    pub words: Option<Vec<u8>>,
    /// `user_patterns_file`: one pattern per line (\c \d \n \p \a \A classes, `\*` repetition, `\\` escape)
    pub patterns: Option<Vec<u8>>,
}
impl UserDicts {
    /// Reads from files (like the Tesseract `user_words_file` / `user_patterns_file` parameters).
    pub fn from_files(
        words: Option<&std::path::Path>,
        patterns: Option<&std::path::Path>,
    ) -> Result<UserDicts, String> {
        let rd = |p: Option<&std::path::Path>| -> Result<Option<Vec<u8>>, String> {
            p.map(|p| std::fs::read(p).map_err(|e| format!("{}: {e}", p.display())))
                .transpose()
        };
        Ok(UserDicts {
            words: rd(words)?,
            patterns: rd(patterns)?,
        })
    }
    /// From the in-memory lists (lines joined with '\n').
    pub fn from_lists<S: AsRef<str>>(words: &[S], patterns: &[S]) -> UserDicts {
        let join = |v: &[S]| -> Option<Vec<u8>> {
            if v.is_empty() {
                None
            } else {
                Some(
                    v.iter()
                        .map(|s| s.as_ref())
                        .collect::<Vec<_>>()
                        .join("\n")
                        .into_bytes(),
                )
            }
        };
        UserDicts {
            words: join(words),
            patterns: join(patterns),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.words.is_none() && self.patterns.is_none()
    }
}

pub struct Dict {
    pub dawgs: Vec<Dawg>,
    successors: Vec<Vec<usize>>,
    punc_index: Option<usize>,
    pub space_delimited_lang: bool,
    /// Dictionary view of the LSTM unicharset (expands with the 6 pattern class characters once patterns are loaded)
    pub unicharset: UnicharsetExt,
    /// the state it was loaded in (taken as the base when the user dictionaries are rebuilt)
    base_unicharset: UnicharsetExt,
}

pub struct LetterResult {
    pub permuter: u8,
    pub updated: Vec<DawgPosition>,
    pub valid_end: bool,
}

impl Dict {
    /// Dict::LoadLSTM + FinishLoad (punc, word, number in that order; no user dictionary).
    pub fn load(comps: &[Option<&[u8]>], unicharset: &Unicharset) -> Option<Dict> {
        Self::load_logged(comps, unicharset).0
    }

    /// `load` + the messages Tesseract prints with `tprintf` while loading dawgs (e.g. when a corrupt dawg is skipped
    /// "Dawg edge 0 has out-of-bounds next_node"); that dawg is skipped and the rest continue.
    pub fn load_logged(
        comps: &[Option<&[u8]>],
        unicharset: &Unicharset,
    ) -> (Option<Dict>, Vec<String>) {
        let mut warn = vec![];
        let d = Self::load_inner(
            comps,
            unicharset,
            &UserDicts::default(),
            DawgSelection::default(),
            &mut warn,
        );
        (d.ok().flatten(), warn)
    }

    /// Dict::LoadLSTM + FinishLoad; if `user` is non-empty the user_words / user_patterns Tries are added too.
    /// `Ok(None)` if there is no dawg at all (Tesseract: "Failed to load any lstm-specific dictionaries").
    /// `Err` if the user file is content Tesseract rejects (Tesseract skips that dawg and continues).
    pub fn load_with_user(
        comps: &[Option<&[u8]>],
        unicharset: &Unicharset,
        user: &UserDicts,
    ) -> Result<Option<Dict>, String> {
        Self::load_selected(comps, unicharset, user, DawgSelection::default())
    }

    /// `load_with_user` + `load_*_dawg` selection (the parameterized form of Dict::LoadLSTM).
    pub fn load_selected(
        comps: &[Option<&[u8]>],
        unicharset: &Unicharset,
        user: &UserDicts,
        sel: DawgSelection,
    ) -> Result<Option<Dict>, String> {
        Self::load_inner(comps, unicharset, user, sel, &mut vec![])
    }

    fn load_inner(
        comps: &[Option<&[u8]>],
        unicharset: &Unicharset,
        user: &UserDicts,
        sel: DawgSelection,
        warn: &mut Vec<String>,
    ) -> Result<Option<Dict>, String> {
        let mut dawgs = vec![];
        for (ci, ty, perm, on) in [
            (18usize, DawgType::Punctuation, PUNC_PERM, sel.punc),
            (19, DawgType::Word, SYSTEM_DAWG_PERM, sel.system),
            (20, DawgType::Number, NUMBER_PERM, sel.number),
        ] {
            if !on {
                continue;
            }
            if let Some(Some(data)) = comps.get(ci) {
                // DawgLoader::Load: a dawg that fails to load is skipped (Tesseract prints its message and continues)
                match SquishedDawg::load_checked(data, ty, perm) {
                    Ok(d) => dawgs.push(Dawg::Squished(d)),
                    Err(e) => {
                        if e.logged {
                            warn.push(e.msg)
                        }
                    }
                }
            }
        }
        let us_data = comps
            .get(crate::model::TESSDATA_LSTM_UNICHARSET)
            .and_then(|c| c.as_deref());
        let base = match us_data {
            Some(d) => UnicharsetExt::parse(d)?,
            None => {
                if !user.is_empty() {
                    return Err("LSTM unicharset missing".into());
                }
                UnicharsetExt::parse(b"0\n")?
            }
        };
        let mut d = Dict {
            dawgs,
            successors: vec![],
            punc_index: None,
            space_delimited_lang: unicharset.space_delimited_lang(),
            unicharset: base.clone(),
            base_unicharset: base,
        };
        let r = d.set_user_dicts(user);
        if d.dawgs.is_empty() {
            return r.map(|_| None);
        }
        r.map(|_| Some(d))
    }

    /// `load_selected`, but a user-dictionary error does not drop the dictionary (Tesseract prints "Error: failed to load"
    /// and skips that Trie, continuing with the other dawgs). Returns: (dictionary, error message).
    pub fn load_selected_lenient(
        comps: &[Option<&[u8]>],
        unicharset: &Unicharset,
        user: &UserDicts,
        sel: DawgSelection,
    ) -> (Option<Dict>, Option<String>) {
        match Self::load_selected(comps, unicharset, &UserDicts::default(), sel) {
            Err(e) => (None, Some(e)),
            Ok(d) => {
                if user.is_empty() {
                    return (d, None);
                }
                // If there is no base dictionary (all system dawgs off), rebuild with the user Tries.
                let mut d = match d {
                    Some(d) => d,
                    None => match Self::empty(comps, unicharset) {
                        Ok(d) => d,
                        Err(e) => return (None, Some(e)),
                    },
                };
                let err = d.set_user_dicts(user).err();
                if d.dawgs.is_empty() {
                    (None, err)
                } else {
                    (Some(d), err)
                }
            }
        }
    }

    /// Dictionary skeleton without dawgs (only if user Tries are to be added).
    fn empty(comps: &[Option<&[u8]>], unicharset: &Unicharset) -> Result<Dict, String> {
        let us_data = comps
            .get(crate::model::TESSDATA_LSTM_UNICHARSET)
            .and_then(|c| c.as_deref())
            .ok_or("LSTM unicharset missing")?;
        let base = UnicharsetExt::parse(us_data)?;
        Ok(Dict {
            dawgs: vec![],
            successors: vec![],
            punc_index: None,
            space_delimited_lang: unicharset.space_delimited_lang(),
            unicharset: base.clone(),
            base_unicharset: base,
        })
    }

    /// Directly from .traineddata bytes (for Engine integration).
    pub fn from_traineddata(data: &[u8], user: &UserDicts) -> Result<Option<Dict>, String> {
        let comps = crate::model::split_traineddata(data)?;
        let us = comps
            .get(crate::model::TESSDATA_LSTM_UNICHARSET)
            .and_then(|c| c.as_deref())
            .ok_or("LSTM unicharset missing")?;
        let unicharset = Unicharset::parse(&String::from_utf8_lossy(us))?;
        Self::load_with_user(&comps, &unicharset, user)
    }

    /// (Re)builds the user Tries: Tesseract order = [system dawgs, user_words, user_patterns].
    /// The unicharset is restored to the state it was loaded in, then the pattern class characters are added (initialize_patterns).
    /// On error that Trie is not added (like Tesseract's "Error: failed to load ..."), the other is still built.
    pub fn set_user_dicts(&mut self, user: &UserDicts) -> Result<(), String> {
        self.dawgs.retain(|d| !d.is_user());
        self.unicharset = self.base_unicharset.clone();
        let mut err = None;
        if let Some(words) = &user.words {
            let mut t = Trie::new(DawgType::Word, USER_DAWG_PERM, self.unicharset.len());
            if t.read_and_add_word_list(words, &self.unicharset) {
                self.dawgs.push(Dawg::Trie(t));
            } else {
                err = Some("user_words: word not found in trie after insertion".to_string());
            }
        }
        if let Some(pats) = &user.patterns {
            let mut t = Trie::new(DawgType::Pattern, USER_PATTERN_PERM, self.unicharset.len());
            t.initialize_patterns(&mut self.unicharset);
            match t.read_pattern_list(pats, &self.unicharset) {
                Ok(_) => self.dawgs.push(Dawg::Trie(t)),
                Err(e) => err = Some(e),
            }
        }
        self.finish_load();
        err.map_or(Ok(()), Err)
    }

    /// Dict::FinishLoad (successors) + punc_dawg_ detection
    fn finish_load(&mut self) {
        self.punc_index = self
            .dawgs
            .iter()
            .position(|d| d.ty() == DawgType::Punctuation && !d.is_user());
        let n = self.dawgs.len();
        self.successors = (0..n)
            .map(|i| {
                (0..n)
                    .filter(|&j| {
                        SUCCESSORS[self.dawgs[i].ty() as usize][self.dawgs[j].ty() as usize]
                    })
                    .collect()
            })
            .collect();
    }

    /// whether a user dictionary/pattern is loaded
    pub fn has_user_dawgs(&self) -> bool {
        self.dawgs.iter().any(|d| d.is_user())
    }

    /// Dict::default_dawgs(suppress_patterns=false)
    pub fn default_dawgs(&self) -> Vec<DawgPosition> {
        let mut v = vec![];
        let punc_avail = self
            .punc_index
            .is_some_and(|p| self.dawgs[p].edge_char_of(0, PATTERN_UNICHAR_ID, true) != NO_EDGE);
        for (i, d) in self.dawgs.iter().enumerate() {
            let subsumed = SUCCESSORS[DawgType::Punctuation as usize][d.ty() as usize];
            if d.ty() == DawgType::Punctuation {
                v.push(DawgPosition::new(-1, NO_EDGE, i as i32, NO_EDGE, false));
            } else if !punc_avail || !subsumed {
                v.push(DawgPosition::new(i as i32, NO_EDGE, -1, NO_EDGE, false));
            }
        }
        v
    }

    #[inline]
    fn starting_node(d: &Dawg, edge_ref: i64) -> i64 {
        if edge_ref == NO_EDGE {
            return 0;
        }
        let n = d.next_node(edge_ref);
        if n == 0 { NO_EDGE } else { n }
    }

    #[inline]
    fn char_for_dawg(us: &Unicharset, ch: i32, d: &Dawg) -> i32 {
        if d.ty() == DawgType::Number && us.is_digit(ch) {
            PATTERN_UNICHAR_ID
        } else {
            ch
        }
    }

    /// Dict::def_letter_is_okay (word_end=false). `permuter` starts at NO_PERM.
    pub fn letter_is_okay(
        &self,
        active: &[DawgPosition],
        us: &Unicharset,
        uid: i32,
    ) -> LetterResult {
        let mut pool: Vec<DawgPosition> = active.to_vec();
        let (permuter, valid_end, r) =
            self.letter_is_okay_pool(&mut pool, 0..active.len(), us, uid);
        LetterResult {
            permuter,
            updated: pool[r].to_vec(),
            valid_end,
        }
    }

    /// Pool version: active positions are `pool[active]`, updated positions are appended to the end of the pool and the range
    /// is returned (if there is no permission the pool is truncated back to its old length). Returns: (permuter, valid_end, current range).
    #[inline]
    pub fn letter_is_okay_pool(
        &self,
        pool: &mut Vec<DawgPosition>,
        active: Range<usize>,
        us: &Unicharset,
        uid: i32,
    ) -> (u8, bool, Range<usize>) {
        self.letter_is_okay_impl::<false>(pool, active, us, uid)
    }

    /// def_letter_is_okay; `WORD_END` = the last letter of the word (may be true in Dict::valid_word).
    fn letter_is_okay_impl<const WORD_END: bool>(
        &self,
        pool: &mut Vec<DawgPosition>,
        active: Range<usize>,
        us: &Unicharset,
        uid: i32,
    ) -> (u8, bool, Range<usize>) {
        let out = pool.len();
        if uid == PATTERN_UNICHAR_ID || uid < 0 {
            return (NO_PERM, false, out..out);
        }
        let word_end = WORD_END;
        let mut curr = NO_PERM;
        let mut valid_end = false;
        for a in active {
            let pos = pool[a];
            let punc = if pos.punc_index >= 0 {
                Some(&self.dawgs[pos.punc_index as usize])
            } else {
                None
            };
            let dawg = if pos.dawg_index >= 0 {
                Some(&self.dawgs[pos.dawg_index as usize])
            } else {
                None
            };
            let Some(dawg) = dawg else {
                let Some(punc) = punc else { continue };
                let punc_node = Self::starting_node(punc, pos.punc_ref);
                let pte = punc.edge_char_of(punc_node, PATTERN_UNICHAR_ID, word_end);
                if pte != NO_EDGE {
                    for &si in &self.successors[pos.punc_index as usize] {
                        let sd = &self.dawgs[si];
                        let ch = Self::char_for_dawg(us, uid, sd);
                        let de = sd.edge_char_of(0, ch, word_end);
                        if de != NO_EDGE {
                            add_unique(
                                pool,
                                out,
                                DawgPosition::new(si as i32, de, pos.punc_index as i32, pte, false),
                            );
                            if sd.perm() > curr {
                                curr = sd.perm();
                            }
                            if sd.end_of_word(de) && punc.end_of_word(pte) {
                                valid_end = true;
                            }
                        }
                    }
                }
                let pe = punc.edge_char_of(punc_node, uid, word_end);
                if pe != NO_EDGE {
                    add_unique(
                        pool,
                        out,
                        DawgPosition::new(-1, NO_EDGE, pos.punc_index as i32, pe, false),
                    );
                    if PUNC_PERM > curr {
                        curr = PUNC_PERM;
                    }
                    if punc.end_of_word(pe) {
                        valid_end = true;
                    }
                }
                continue;
            };
            if let Some(punc) = punc
                && dawg.end_of_word(pos.dawg_ref)
            {
                let punc_node = Self::starting_node(punc, pos.punc_ref);
                let pe = if punc_node == NO_EDGE {
                    NO_EDGE
                } else {
                    punc.edge_char_of(punc_node, uid, word_end)
                };
                if pe != NO_EDGE {
                    add_unique(
                        pool,
                        out,
                        DawgPosition::new(
                            pos.dawg_index as i32,
                            pos.dawg_ref,
                            pos.punc_index as i32,
                            pe,
                            true,
                        ),
                    );
                    if dawg.perm() > curr {
                        curr = dawg.perm();
                    }
                    if punc.end_of_word(pe) {
                        valid_end = true;
                    }
                }
            }
            if pos.back_to_punc {
                continue;
            }
            if let Dawg::Trie(t) = dawg
                && t.ty == DawgType::Pattern
            {
                // Dict::ProcessPatternEdges
                let node = Self::starting_node(dawg, pos.dawg_ref);
                let mut pats: Vec<i32> = Vec::with_capacity(8);
                pats.push(uid);
                t.unichar_id_to_patterns(uid, &self.unicharset, &mut pats);
                for &up in &pats {
                    for k in 0..2 {
                        let edge = if k == 0 {
                            t.edge_char_of(node, up, word_end)
                        } else {
                            t.pattern_loop_edge(pos.dawg_ref, up, word_end)
                        };
                        if edge == NO_EDGE {
                            continue;
                        }
                        if t.perm > curr {
                            curr = t.perm;
                        }
                        if t.end_of_word(edge) {
                            valid_end = true;
                        }
                        add_unique(
                            pool,
                            out,
                            DawgPosition::new(
                                pos.dawg_index as i32,
                                edge,
                                pos.punc_index as i32,
                                pos.punc_ref,
                                pos.back_to_punc,
                            ),
                        );
                    }
                }
                continue;
            }
            let node = Self::starting_node(dawg, pos.dawg_ref);
            let edge = if node == NO_EDGE {
                NO_EDGE
            } else {
                dawg.edge_char_of(node, Self::char_for_dawg(us, uid, dawg), word_end)
            };
            if edge != NO_EDGE {
                if WORD_END && punc.is_some_and(|p| !p.end_of_word(pos.punc_ref)) {
                    continue; // punctuation constraint not satisfied at the end of the word
                }
                if dawg.perm() > curr {
                    curr = dawg.perm();
                }
                if dawg.end_of_word(edge) && punc.is_none_or(|p| p.end_of_word(pos.punc_ref)) {
                    valid_end = true;
                }
                add_unique(
                    pool,
                    out,
                    DawgPosition::new(
                        pos.dawg_index as i32,
                        edge,
                        pos.punc_index as i32,
                        pos.punc_ref,
                        false,
                    ),
                );
            }
        }
        // since dawg_args->permuter starts at NO_PERM the result is always curr_perm.
        if curr == NO_PERM {
            pool.truncate(out);
        }
        (curr, valid_end, out..pool.len())
    }

    /// Dict::valid_word(word, numbers_ok) (no hyphen joining: hyphen_word_ is never built in the LSTM dictionary).
    /// Returns: the word's permuter if valid, otherwise NO_PERM.
    pub fn valid_word(&self, us: &Unicharset, ids: &[i32], numbers_ok: bool) -> u8 {
        if ids.is_empty() {
            return NO_PERM;
        }
        let mut pool = self.default_dawgs();
        let mut active = 0..pool.len();
        let mut perm = NO_PERM;
        let last = ids.len() - 1;
        for (i, &id) in ids.iter().enumerate() {
            let (curr, _, upd) = if i == last {
                self.letter_is_okay_impl::<true>(&mut pool, active.clone(), us, id)
            } else {
                self.letter_is_okay_impl::<false>(&mut pool, active.clone(), us, id)
            };
            // dawg_args->permuter update (COMPOUND_PERM is preserved)
            if perm == NO_PERM || curr == NO_PERM || (curr != PUNC_PERM && perm != COMPOUND_PERM) {
                perm = curr;
            }
            if perm == NO_PERM {
                break;
            }
            active = upd;
        }
        if valid_word_permuter(perm, numbers_ok) {
            perm
        } else {
            NO_PERM
        }
    }
}

/// context.cpp case_state_table
const CASE_STATE: [[i8; 4]; 6] = [
    [0, 1, 5, 4],
    [0, 3, 2, 4],
    [0, -1, 2, -1],
    [0, 3, -1, 4],
    [0, -1, -1, 4],
    [5, -1, 2, -1],
];

/// Dict::case_ok
pub fn case_ok(us: &UnicharsetExt, ids: &[i32]) -> bool {
    let mut state = 0i8;
    for &id in ids {
        let col = if us.is_upper(id) {
            1
        } else if us.is_lower(id) {
            2
        } else if us.is_digit(id) {
            3
        } else {
            0
        };
        state = CASE_STATE[state as usize][col];
        if state == -1 {
            return false;
        }
    }
    state != 5
}

/// Dict::LengthOfShortestAlphaRun
pub fn length_of_shortest_alpha_run(us: &UnicharsetExt, ids: &[i32]) -> i32 {
    let mut shortest = i32::MAX;
    let mut curr = 0;
    for &id in ids {
        if us.is_alpha(id) {
            curr += 1;
        } else if curr > 0 {
            if curr < shortest {
                shortest = curr;
            }
            curr = 0;
        }
    }
    if curr > 0 && curr < shortest {
        shortest = curr;
    } else if shortest == i32::MAX {
        shortest = 0;
    }
    shortest
}

/// Dict's stopper parameters. Since the LSTM dictionary is built with its own `CCUtil` parameters
/// (`new Dict(&ccutil_)`) these are always the defaults; if there is no LSTM dictionary Tesseract's own Dict
/// is used and the values can be changed with `-c`.
#[derive(Clone, Copy, Debug)]
pub struct StopperParams {
    pub nondict_certainty_base: f64,
    pub smallword_size: i32,
    pub certainty_per_char: f64,
    pub no_acceptable_choices: bool,
}
impl Default for StopperParams {
    fn default() -> Self {
        StopperParams {
            nondict_certainty_base: -2.50,
            smallword_size: 2,
            certainty_per_char: -0.50,
            no_acceptable_choices: false,
        }
    }
}

/// Dict::AcceptableResult (reject_offset_ = 0; in an LSTM word best_choices is a single choice).
/// `dict`: the stopper dictionary (if absent, dictionary-less: valid_word is always NO_PERM). `certainty`: the scaled
/// word certainty after SearchWords.
pub fn acceptable_result(
    dict: Option<&Dict>,
    us: &Unicharset,
    ext: &UnicharsetExt,
    ids: &[i32],
    certainty: f32,
    p: &StopperParams,
) -> bool {
    if ids.is_empty() {
        return false;
    }
    let mut threshold = (p.nondict_certainty_base - 0.0) as f32;
    let valid = dict.is_some_and(|d| d.valid_word(us, ids, false) != NO_PERM);
    if valid && case_ok(ext, ids) {
        let word_size = (length_of_shortest_alpha_run(ext, ids) - p.smallword_size).max(0);
        threshold = (threshold as f64 + word_size as f64 * p.certainty_per_char) as f32;
    }
    certainty > threshold && !p.no_acceptable_choices
}
