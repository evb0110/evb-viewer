// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccutil/unicharset.cpp, src/ccutil/unicharmap.cpp
//   (C) Copyright 2006, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! The part of UNICHARSET needed by the dictionary (Trie / user dictionary / pattern) side:
//! the `load_via_fgets` insertion logic (including old_style_included_), `CleanupString`, `encode_string`
//! (UNICHARMAP::minmatch + shortest-first DFS), `step`, `unichar_to_id`, `unichar_insert`,
//! character properties (alpha/lower/upper/digit/punct), direction and mirror.
use std::collections::{HashMap, HashSet};

/// `MAX_NUM_CLASSES` (matchdefs.h): the largest unicharset Tesseract 5.5.4 accepts
pub const MAX_NUM_CLASSES: i64 = i16::MAX as i64;
/// Start of Tesseract 5.5.4's duplicate-unichar message: `fprintf(stderr, "%s:%d unichar %d has a duplicate
/// or empty representation\n", __FILE__, __LINE__, id)`. `__FILE__` as in the Homebrew build of 5.5.4
/// (other builds may print a different path).
pub const DUP_UNICHAR_MSG_PREFIX: &str = "src/ccutil/unicharset.cpp:909 unichar ";

/// `stream >> std::hex >> properties` (`UNICHARSET::load_via_fgets`, unsigned int, classic locale) on one
/// whitespace-delimited token: an optional sign, an optional `0x`/`0X` prefix and the longest run of hex
/// digits. The extraction stops at the first other byte without failing, so the rest of the token is
/// what the following extractions read. Returns (value, bytes consumed); `None` = stream failure (no
/// digit, or a value that does not fit in 32 bits).
pub(crate) fn istream_hex_prefix(tok: &[u8]) -> Option<(u32, usize)> {
    let mut i = 0;
    let neg = match tok.first() {
        Some(b'-') => {
            i = 1;
            true
        }
        Some(b'+') => {
            i = 1;
            false
        }
        _ => false,
    };
    if tok.len() > i + 2
        && tok[i] == b'0'
        && (tok[i + 1] | 0x20) == b'x'
        && tok[i + 2].is_ascii_hexdigit()
    {
        i += 2;
    }
    let start = i;
    while i < tok.len() && tok[i].is_ascii_hexdigit() {
        i += 1;
    }
    if i == start {
        return None;
    }
    let v = u32::from_str_radix(std::str::from_utf8(&tok[start..i]).ok()?, 16).ok()?;
    Some((if neg { v.wrapping_neg() } else { v }, i))
}

pub const INVALID_UNICHAR_ID: i32 = -1;
/// UNICHAR_LEN (unichar.h)
pub const UNICHAR_LEN: usize = 30;

const ISALPHA: u32 = 0x1;
const ISLOWER: u32 = 0x2;
const ISUPPER: u32 = 0x4;
const ISDIGIT: u32 = 0x8;
const ISPUNCT: u32 = 0x10;
/// UNICHARSET::U_RIGHT_TO_LEFT / U_RIGHT_TO_LEFT_ARABIC
const U_RIGHT_TO_LEFT: i32 = 1;
const U_RIGHT_TO_LEFT_ARABIC: i32 = 13;

/// UNICHARSET::kCleanupMaps
const CLEANUP_MAPS: [(&str, &str); 3] = [("\u{0640}", ""), ("\u{fb01}", "fi"), ("\u{fb02}", "fl")];
/// UNICHARSET::kCustomLigatures (id_to_unichar_ext)
const CUSTOM_LIGATURES: [(&str, &str); 5] = [
    ("ct", "\u{E003}"),
    ("ſh", "\u{E006}"),
    ("ſi", "\u{E007}"),
    ("ſl", "\u{E008}"),
    ("ſſ", "\u{E009}"),
];

/// The representation mapping of id_to_unichar_ext: the custom ligatures in the private use area
/// (U+E000..U+F8FF) are resolved from the kCustomLigatures table, the rest are returned as is.
pub fn ext_repr(s: &str) -> &str {
    if let Some(c) = s.chars().next()
        && ('\u{E000}'..='\u{F8FF}').contains(&c)
        && let Some((lig, _)) = CUSTOM_LIGATURES.iter().find(|(_, p)| *p == s)
    {
        return lig;
    }
    s
}

/// UNICHAR::utf8_step
pub fn utf8_step(b: u8) -> usize {
    match b {
        0x00..=0x7f => 1,
        0x80..=0xbf => 0,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 0,
    }
}

/// UNICHARSET::CleanupString
pub fn cleanup_string(s: &[u8]) -> Vec<u8> {
    let mut r = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() && s[i] != 0 {
        match CLEANUP_MAPS
            .iter()
            .find(|(k, _)| s[i..].starts_with(k.as_bytes()))
        {
            Some((k, v)) => {
                r.extend_from_slice(v.as_bytes());
                i += k.len();
            }
            None => {
                r.push(s[i]);
                i += 1;
            }
        }
    }
    r
}

#[derive(Clone, Debug)]
pub struct UnicharsetExt {
    /// id -> representation (byte string; id 0 = " ")
    pub reps: Vec<Vec<u8>>,
    props: Vec<u32>,
    direction: Vec<i32>,
    mirror: Vec<i32>,
    /// UNICHARMAP: representation -> id
    ids: HashMap<Vec<u8>, i32>,
    /// UNICHARMAP nodes: all prefixes of the registered representations (for minmatch)
    prefixes: HashSet<Vec<u8>>,
    old_style_included: bool,
}

impl UnicharsetExt {
    fn empty() -> Self {
        UnicharsetExt {
            reps: vec![],
            props: vec![],
            direction: vec![],
            mirror: vec![],
            ids: HashMap::new(),
            prefixes: HashSet::new(),
            old_style_included: false,
        }
    }

    /// UNICHARSET::load_via_fgets (only the fields needed for the dictionary).
    pub fn parse(text: &[u8]) -> Result<Self, String> {
        let mut us = Self::empty();
        let mut lines = text.split(|&b| b == b'\n');
        let first = lines.next().ok_or("empty unicharset")?;
        let n: i64 = String::from_utf8_lossy(first)
            .trim()
            .parse()
            .map_err(|_| "unicharset size")?;
        // 5.5.4: a size <= 0 is rejected; a size above MAX_NUM_CLASSES (legacy classifier arrays) too
        if n <= 0 {
            return Err(format!("unicharset size {n}"));
        }
        if n > MAX_NUM_CLASSES {
            return Err(format!(
                "Error: unicharset has {n} characters, more than MAX_NUM_CLASSES {MAX_NUM_CLASSES}"
            ));
        }
        let n = n as usize;
        for id in 0..n {
            let l = lines.next().ok_or("truncated unicharset")?;
            let mut toks: Vec<&[u8]> = l
                .split(|b| b.is_ascii_whitespace())
                .filter(|t| !t.is_empty())
                .collect();
            if toks.len() < 2 {
                return Err(format!("unicharset line {id}"));
            }
            let uni = toks[0];
            let (props, used) = istream_hex_prefix(toks[1]).ok_or("unicharset property")?;
            // the unread rest of the properties token is what the next extraction reads
            if used < toks[1].len() {
                let rest = &toks[1][used..];
                toks.insert(2, rest);
            }
            let num = |i: usize| -> Option<i64> {
                toks.get(i)
                    .and_then(|t| String::from_utf8_lossy(t).parse::<i64>().ok())
            };
            // Full form: "<uni> <props> a,b,c,d,e,f,g,h,i,j <script> <other_case> <direction> <mirror> [normed]"
            // Short forms: "<uni> <props> a,b,c,d <script> <other_case> <direction> <mirror>" or "<uni> <props> <script> [other_case]"
            let (mut direction, mut mirror) = (0i64, n as i64);
            // `stream >> min_bottom >> c1 ...` fails unless the field starts like a number (then every
            // comma form fails and only the script is read)
            if toks.len() > 2
                && toks[2].contains(&b',')
                && toks[2]
                    .first()
                    .is_some_and(|&b| b.is_ascii_digit() || b == b'-' || b == b'+')
            {
                let commas = toks[2].iter().filter(|&&b| b == b',').count();
                if (commas == 9 || commas == 3)
                    && toks.len() >= 7
                    && let (Some(d), Some(m)) = (num(5), num(6))
                {
                    direction = d;
                    mirror = m;
                }
            }
            if uni == b"NULL" {
                us.unichar_insert(b" ", false);
            } else {
                us.unichar_insert_backwards_compatible(uni);
            }
            // 5.5.4: a duplicate or empty representation makes the insert a no-op -> the file is rejected
            if us.reps.len() != id + 1 {
                return Err(format!(
                    "{DUP_UNICHAR_MSG_PREFIX}{id} has a duplicate or empty representation"
                ));
            }
            // set_* calls are made by id
            if us.props.len() <= id {
                us.props.resize(id + 1, 0);
                us.direction.resize(id + 1, 0);
                us.mirror.resize(id + 1, 0);
            }
            us.props[id] = props;
            us.direction[id] = direction as i32;
            us.mirror[id] = if mirror < n as i64 && mirror >= 0 {
                mirror as i32
            } else {
                id as i32
            };
        }
        Ok(us)
    }

    pub fn len(&self) -> usize {
        self.reps.len()
    }
    pub fn is_empty(&self) -> bool {
        self.reps.is_empty()
    }
    #[inline]
    fn prop(&self, id: i32) -> u32 {
        if id >= 0 {
            self.props.get(id as usize).copied().unwrap_or(0)
        } else {
            0
        }
    }
    pub fn is_alpha(&self, id: i32) -> bool {
        self.prop(id) & ISALPHA != 0
    }
    pub fn is_lower(&self, id: i32) -> bool {
        self.prop(id) & ISLOWER != 0
    }
    pub fn is_upper(&self, id: i32) -> bool {
        self.prop(id) & ISUPPER != 0
    }
    pub fn is_digit(&self, id: i32) -> bool {
        self.prop(id) & ISDIGIT != 0
    }
    pub fn is_punctuation(&self, id: i32) -> bool {
        self.prop(id) & ISPUNCT != 0
    }
    pub fn mirror(&self, id: i32) -> i32 {
        self.mirror.get(id as usize).copied().unwrap_or(id)
    }
    /// UNICHARSET::get_direction (undefined id: 0 = U_LEFT_TO_RIGHT)
    pub fn direction(&self, id: i32) -> i32 {
        if id >= 0 {
            self.direction.get(id as usize).copied().unwrap_or(0)
        } else {
            0
        }
    }
    pub fn is_rtl(&self, id: i32) -> bool {
        let d = self.direction.get(id as usize).copied().unwrap_or(0);
        d == U_RIGHT_TO_LEFT || d == U_RIGHT_TO_LEFT_ARABIC
    }

    /// UNICHARSET::id_to_unichar_ext
    pub fn id_to_unichar_ext(&self, id: i32) -> &str {
        if id < 0 || id as usize >= self.reps.len() {
            return "";
        }
        ext_repr(std::str::from_utf8(&self.reps[id as usize]).unwrap_or(""))
    }

    /// UNICHARMAP::contains(str, length)
    fn contains(&self, s: &[u8]) -> bool {
        !s.is_empty() && s[0] != 0 && s.len() <= UNICHAR_LEN && self.ids.contains_key(s)
    }
    /// UNICHARMAP::minmatch
    fn minmatch(&self, s: &[u8]) -> usize {
        let mut i = 0;
        while i < s.len() && s[i] != 0 {
            if !self.prefixes.contains(&s[..=i]) {
                return 0;
            }
            if self.ids.contains_key(&s[..=i]) {
                return i + 1;
            }
            i += 1;
        }
        0
    }

    /// UNICHARSET::unichar_to_id(str, length)
    pub fn unichar_to_id(&self, s: &[u8]) -> i32 {
        if s.is_empty() || s.len() > UNICHAR_LEN {
            return INVALID_UNICHAR_ID;
        }
        let cleaned = if self.old_style_included {
            s.to_vec()
        } else {
            cleanup_string(s)
        };
        if self.contains(&cleaned) {
            self.ids[&cleaned]
        } else {
            INVALID_UNICHAR_ID
        }
    }

    /// UNICHARSET::encode_string (recursive, shortest match first DFS) + failed-position memo.
    ///
    /// The memo does not change the result: if a search starting at an `idx` completes (without encoding the whole string)
    /// the farthest position that search reached has already been recorded in `best_total` (`best_total` only increases); a same
    /// search from after `idx` visits the same positions, and since none of them is `> best_total` it cannot change the best
    /// encoding and cannot reach full success either, i.e. it is side-effect free and can be skipped. Tesseract's
    /// memo-less search is exponential on ambiguous unicharsets (fuzz: min/unicharset-{6,7,8}.bin); with this
    /// every position is opened at most once. `dead[i]`: the search from `i` completed and failed.
    #[allow(clippy::too_many_arguments)]
    fn encode_rec(
        &self,
        s: &[u8],
        idx: usize,
        enc: &mut Vec<i32>,
        lens: &mut Vec<u8>,
        best_total: &mut usize,
        best_enc: &mut Vec<i32>,
        best_lens: &mut Vec<u8>,
        dead: &mut [bool],
    ) {
        let n = s.len();
        if dead[idx] {
            return;
        }
        if idx > *best_total {
            *best_total = idx;
            best_enc.clone_from(enc);
            best_lens.clone_from(lens);
        }
        if idx == n {
            return;
        }
        let enc_index = enc.len();
        let mut length = self.minmatch(&s[idx..]);
        if length == 0 || idx + length > n {
            dead[idx] = true;
            return;
        }
        loop {
            if self.contains(&s[idx..idx + length]) {
                enc.push(self.ids[&s[idx..idx + length]]);
                lens.push(length as u8);
                self.encode_rec(
                    s,
                    idx + length,
                    enc,
                    lens,
                    best_total,
                    best_enc,
                    best_lens,
                    dead,
                );
                if *best_total == n {
                    return;
                }
                enc.truncate(enc_index);
                lens.truncate(enc_index);
            }
            let mut step = utf8_step(s.get(idx + length).copied().unwrap_or(0));
            if step == 0 {
                step = 1;
            }
            length += step;
            if !(length <= UNICHAR_LEN && idx + length <= n) {
                break;
            }
        }
        dead[idx] = true;
    }

    /// UNICHARSET::encode_string(str, give_up_on_failure=true, ...): (perfect or not, ids, byte lengths)
    pub fn encode_string(&self, s: &[u8]) -> (bool, Vec<i32>, Vec<u8>) {
        let n = s.iter().position(|&b| b == 0).unwrap_or(s.len());
        let s = &s[..n];
        let (mut enc, mut lens, mut best_enc, mut best_lens) = (vec![], vec![], vec![], vec![]);
        let mut pos = 0usize;
        if !s.is_empty() {
            let mut dead = vec![false; n + 1];
            self.encode_rec(
                s,
                0,
                &mut enc,
                &mut lens,
                &mut pos,
                &mut best_enc,
                &mut best_lens,
                &mut dead,
            );
        }
        (pos == s.len(), best_enc, best_lens)
    }

    /// UNICHARSET::encode_string(str, give_up_on_failure=false, ...): an unmatched UTF-8 character is
    /// skipped as INVALID_UNICHAR_ID and encoding continues.
    pub fn encode_string_lossy(&self, s: &[u8]) -> Vec<i32> {
        let n = s.iter().position(|&b| b == 0).unwrap_or(s.len());
        let s = &s[..n];
        let (mut enc, mut lens, mut best_enc, mut best_lens) = (vec![], vec![], vec![], vec![]);
        let mut pos = 0usize;
        // The failed-position memo is also valid across rounds: every failed position stays behind the farthest
        // position reached in that round (`pos`), and a new round starts beyond `pos`.
        let mut dead = vec![false; n + 1];
        while pos < n {
            self.encode_rec(
                s,
                pos,
                &mut enc,
                &mut lens,
                &mut pos,
                &mut best_enc,
                &mut best_lens,
                &mut dead,
            );
            if pos < n {
                let mut step = utf8_step(s[pos]);
                if step == 0 {
                    step = 1;
                }
                best_enc.push(INVALID_UNICHAR_ID);
                best_lens.push(step as u8);
                pos += step;
                enc.clone_from(&best_enc);
                lens.clone_from(&best_lens);
            }
        }
        best_enc
    }

    /// UNICHARSET::set_black_and_whitelist -> an `enabled` mask per unichar id.
    /// An empty whitelist leaves everything enabled; a blacklist disables; unblacklist re-enables.
    pub fn black_and_whitelist_mask(
        &self,
        blacklist: &str,
        whitelist: &str,
        unblacklist: &str,
    ) -> Vec<bool> {
        let def_enabled = whitelist.is_empty();
        let mut m = vec![def_enabled; self.len()];
        let mut apply = |list: &str, v: bool| {
            if list.is_empty() {
                return;
            }
            for id in self.encode_string_lossy(list.as_bytes()) {
                if id != INVALID_UNICHAR_ID && (id as usize) < m.len() {
                    m[id as usize] = v;
                }
            }
        };
        apply(whitelist, true);
        apply(blacklist, false);
        apply(unblacklist, true);
        m
    }

    /// UNICHARSET::step
    pub fn step(&self, s: &[u8]) -> usize {
        let (_, enc, lens) = self.encode_string(s);
        if enc.is_empty() || enc[0] == INVALID_UNICHAR_ID {
            0
        } else {
            lens[0] as usize
        }
    }

    /// UNICHARSET::unichar_insert
    pub fn unichar_insert(&mut self, repr: &[u8], old_style: bool) {
        if old_style {
            self.old_style_included = true;
        }
        let cleaned = if self.old_style_included {
            repr.to_vec()
        } else {
            cleanup_string(repr)
        };
        if cleaned.is_empty() || self.contains(&cleaned) {
            return;
        }
        if !self.old_style_included && self.encode_string(&cleaned).0 {
            return;
        }
        let mut rep = cleaned;
        rep.truncate(UNICHAR_LEN);
        let id = self.reps.len() as i32;
        for i in 1..=rep.len() {
            self.prefixes.insert(rep[..i].to_vec());
        }
        self.ids.insert(rep.clone(), id);
        self.reps.push(rep);
        self.props.push(0);
        self.direction.push(0);
        self.mirror.push(id);
    }

    /// UNICHARSET::unichar_insert_backwards_compatible
    fn unichar_insert_backwards_compatible(&mut self, repr: &[u8]) {
        let cleaned = cleanup_string(repr);
        if cleaned != repr {
            self.unichar_insert(repr, true);
        } else {
            let old = self.len();
            self.unichar_insert(repr, false);
            if self.len() == old {
                self.unichar_insert(repr, true);
            }
        }
    }

    /// WERD_CHOICE(const char*, const UNICHARSET&): CleanupString + encode_string; an empty word if it fails.
    pub fn encode_word(&self, s: &[u8]) -> Vec<i32> {
        let cleaned = cleanup_string(s);
        let (ok, enc, _) = self.encode_string(&cleaned);
        if ok { enc } else { vec![] }
    }
}
