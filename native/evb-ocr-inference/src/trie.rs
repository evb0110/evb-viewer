// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/dict/trie.cpp, src/dict/trie.h
//   (c) Copyright 1987, Hewlett-Packard Company.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Tesseract `Trie` (trie.cpp/trie.h) port: dynamic dawg built at load time for the user dictionary
//! (`user_words`) and user patterns (`user_patterns`). The EDGE_RECORD / EDGE_REF bit layout,
//! forward/backward edge vectors, sorted insertion + binary search at the root node, linear search at
//! other nodes, the root backward-edge free list and the pattern self-loops (`\*`) are preserved
//! bit-exact; thus the EDGE_REF values seen by `def_letter_is_okay` (and add_unique equalities) are
//! identical to Tesseract.
use crate::dict::{DawgType, NO_EDGE};
use crate::unichar::{INVALID_UNICHAR_ID, UnicharsetExt};

const FORWARD_EDGE: i32 = 0;
const BACKWARD_EDGE: i32 = 1;
const MARKER_FLAG: u64 = 1;
const DIRECTION_FLAG: u64 = 2;
const WERD_END_FLAG: u64 = 4;
const NUM_FLAG_BITS: u32 = 3;
/// dict.h CHARS_PER_LINE (fgets buffer size)
const CHARS_PER_LINE: usize = 500;

/// Trie::kAlphaPatternUnicode ... kUpperPatternUnicode
pub const PATTERN_UNICODES: [&str; 6] = [
    "\u{2000}", "\u{2001}", "\u{2002}", "\u{2003}", "\u{2004}", "\u{2005}",
];

#[derive(Clone, Default, Debug)]
struct TrieNode {
    fwd: Vec<u64>,
    bwd: Vec<u64>,
}

#[derive(Clone, Debug)]
pub struct Trie {
    pub ty: DawgType,
    pub perm: u8,
    nodes: Vec<TrieNode>,
    root_back_freelist: Vec<i64>,
    num_edges: u64,
    unicharset_size: i32,
    flag_start_bit: u32,
    next_node_start_bit: u32,
    letter_mask: u64,
    next_node_mask: u64,
    deref_node_index_mask: u64,
    alpha_pattern: i32,
    digit_pattern: i32,
    alphanum_pattern: i32,
    punc_pattern: i32,
    lower_pattern: i32,
    upper_pattern: i32,
    initialized_patterns: bool,
}

/// dawg.cpp CeilLog2 (actually the bit length)
fn ceil_log2(mut n: u32) -> u32 {
    let mut bits = 0;
    while n > 0 {
        n >>= 1;
        bits += 1;
    }
    bits
}

/// fgets(CHARS_PER_LINE) + chomp_string: splits the file into the lines Tesseract reads.
pub fn fgets_lines(data: &[u8]) -> Vec<Vec<u8>> {
    let mut out = vec![];
    let mut i = 0;
    while i < data.len() {
        let mut j = i;
        while j < data.len() && j - i < CHARS_PER_LINE - 1 {
            j += 1;
            if data[j - 1] == b'\n' {
                break;
            }
        }
        let mut l = data[i..j].to_vec();
        // C string: terminates at the first NUL
        if let Some(z) = l.iter().position(|&b| b == 0) {
            l.truncate(z);
        }
        while matches!(l.last(), Some(b'\n') | Some(b'\r')) {
            l.pop();
        }
        out.push(l);
        i = j;
    }
    out
}

impl Trie {
    /// Trie(type, lang, perm, unicharset_size, debug_level)
    pub fn new(ty: DawgType, perm: u8, unicharset_size: usize) -> Trie {
        let fsb = ceil_log2(unicharset_size as u32);
        let letter_mask = !(!0u64 << fsb);
        let mut t = Trie {
            ty,
            perm,
            nodes: vec![],
            root_back_freelist: vec![],
            num_edges: 0,
            unicharset_size: unicharset_size as i32,
            flag_start_bit: fsb,
            next_node_start_bit: fsb + NUM_FLAG_BITS,
            letter_mask,
            next_node_mask: !0u64 << (fsb + NUM_FLAG_BITS),
            deref_node_index_mask: !letter_mask,
            alpha_pattern: 0,
            digit_pattern: 0,
            alphanum_pattern: 0,
            punc_pattern: 0,
            lower_pattern: 0,
            upper_pattern: 0,
            initialized_patterns: false,
        };
        t.new_dawg_node();
        t
    }

    // ------------------------------------------------------------ EDGE_RECORD accessors (Dawg)
    #[inline]
    fn next_node_from_edge_rec(&self, r: u64) -> i64 {
        ((r & self.next_node_mask) >> self.next_node_start_bit) as i64
    }
    #[inline]
    fn marker_flag_from_edge_rec(&self, r: u64) -> bool {
        r & (MARKER_FLAG << self.flag_start_bit) != 0
    }
    #[inline]
    fn end_of_word_from_edge_rec(&self, r: u64) -> bool {
        r & (WERD_END_FLAG << self.flag_start_bit) != 0
    }
    #[inline]
    fn unichar_id_from_edge_rec(&self, r: u64) -> i32 {
        (r & self.letter_mask) as i32
    }
    #[inline]
    fn edge_rec_match(
        next_node: i64,
        word_end: bool,
        uid: i32,
        other_next: i64,
        other_we: bool,
        other_uid: i32,
    ) -> bool {
        uid == other_uid
            && (next_node == NO_EDGE || next_node == other_next)
            && (!word_end || word_end == other_we)
    }
    #[inline]
    fn given_greater_than_edge_rec(&self, next_node: i64, word_end: bool, uid: i32, r: u64) -> i32 {
        let cu = self.unichar_id_from_edge_rec(r);
        let cn = self.next_node_from_edge_rec(r);
        let cw = self.end_of_word_from_edge_rec(r);
        if Self::edge_rec_match(next_node, word_end, uid, cn, cw, cu) {
            return 0;
        }
        if uid > cu {
            return 1;
        }
        if uid == cu {
            if next_node > cn {
                return 1;
            }
            if next_node == cn && word_end && !cw {
                return 1;
            }
        }
        -1
    }
    #[inline]
    fn deref(&self, edge_ref: i64) -> (usize, usize) {
        let edge_index = ((edge_ref as u64) & self.letter_mask) as i32;
        let node_index =
            (((edge_ref as u64) & self.deref_node_index_mask) >> self.flag_start_bit) as i32;
        (node_index as usize, edge_index as usize)
    }
    #[inline]
    fn deref_rec(&self, edge_ref: i64) -> u64 {
        let (n, e) = self.deref(edge_ref);
        self.nodes[n].fwd[e]
    }
    #[inline]
    fn make_edge_ref(&self, node: i64, edge_index: i64) -> i64 {
        (node << self.flag_start_bit) | edge_index
    }
    fn link_edge(&self, nxt: i64, repeats: bool, direction: i32, word_end: bool, uid: i32) -> u64 {
        let mut flags = 0u64;
        if repeats {
            flags |= MARKER_FLAG;
        }
        if word_end {
            flags |= WERD_END_FLAG;
        }
        if direction == BACKWARD_EDGE {
            flags |= DIRECTION_FLAG;
        }
        ((nxt as u64) << self.next_node_start_bit)
            | (flags << self.flag_start_bit)
            | (uid as i64 as u64)
    }

    // ------------------------------------------------------------ search
    /// Trie::edge_char_of (private, directed version): returns the index of the found edge.
    fn edge_char_of_dir(
        &self,
        node_ref: i64,
        next_node: i64,
        direction: i32,
        word_end: bool,
        uid: i32,
    ) -> Option<usize> {
        if node_ref == NO_EDGE {
            return None;
        }
        let node = &self.nodes[node_ref as usize];
        let vec = if direction == FORWARD_EDGE {
            &node.fwd
        } else {
            &node.bwd
        };
        if node_ref == 0 && direction == FORWARD_EDGE {
            let (mut start, mut end) = (0i64, vec.len() as i64 - 1);
            while start <= end {
                let k = (start + end) >> 1;
                match self.given_greater_than_edge_rec(next_node, word_end, uid, vec[k as usize]) {
                    0 => return Some(k as usize),
                    1 => start = k + 1,
                    _ => end = k - 1,
                }
            }
        } else {
            for (i, &r) in vec.iter().enumerate() {
                if Self::edge_rec_match(
                    next_node,
                    word_end,
                    uid,
                    self.next_node_from_edge_rec(r),
                    self.end_of_word_from_edge_rec(r),
                    self.unichar_id_from_edge_rec(r),
                ) {
                    return Some(i);
                }
            }
        }
        None
    }

    /// Dawg::edge_char_of (public): either EDGE_REF or NO_EDGE
    #[inline]
    pub fn edge_char_of(&self, node: i64, uid: i32, word_end: bool) -> i64 {
        match self.edge_char_of_dir(node, NO_EDGE, FORWARD_EDGE, word_end, uid) {
            Some(i) => self.make_edge_ref(node, i as i64),
            None => NO_EDGE,
        }
    }
    #[inline]
    pub fn next_node(&self, edge_ref: i64) -> i64 {
        if edge_ref == NO_EDGE || self.num_edges == 0 {
            return NO_EDGE;
        }
        self.next_node_from_edge_rec(self.deref_rec(edge_ref))
    }
    #[inline]
    pub fn end_of_word(&self, edge_ref: i64) -> bool {
        if edge_ref == NO_EDGE || self.num_edges == 0 {
            return false;
        }
        self.end_of_word_from_edge_rec(self.deref_rec(edge_ref))
    }
    /// Trie::pattern_loop_edge
    #[inline]
    pub fn pattern_loop_edge(&self, edge_ref: i64, uid: i32, word_end: bool) -> i64 {
        if edge_ref == NO_EDGE {
            return NO_EDGE;
        }
        let r = self.deref_rec(edge_ref);
        if self.marker_flag_from_edge_rec(r)
            && uid == self.unichar_id_from_edge_rec(r)
            && word_end == self.end_of_word_from_edge_rec(r)
        {
            edge_ref
        } else {
            NO_EDGE
        }
    }
    /// Trie::unichar_id_to_patterns
    pub fn unichar_id_to_patterns(&self, uid: i32, us: &UnicharsetExt, v: &mut Vec<i32>) {
        let is_alpha = us.is_alpha(uid);
        if is_alpha {
            v.push(self.alpha_pattern);
            v.push(self.alphanum_pattern);
            if us.is_lower(uid) {
                v.push(self.lower_pattern);
            } else if us.is_upper(uid) {
                v.push(self.upper_pattern);
            }
        }
        if us.is_digit(uid) {
            v.push(self.digit_pattern);
            if !is_alpha {
                v.push(self.alphanum_pattern);
            }
        }
        if us.is_punctuation(uid) {
            v.push(self.punc_pattern);
        }
    }

    /// Dawg::prefix_in_dawg(word, requires_complete=true)
    pub fn word_in_dawg(&self, word: &[i32]) -> bool {
        if word.is_empty() {
            return false;
        }
        let mut node = 0i64;
        let end = word.len() - 1;
        for &c in &word[..end] {
            let e = self.edge_char_of(node, c, false);
            if e == NO_EDGE {
                return false;
            }
            node = self.next_node(e);
            if node == 0 {
                return false;
            }
        }
        self.edge_char_of(node, word[end], true) != NO_EDGE
    }

    // ------------------------------------------------------------ construction
    fn new_dawg_node(&mut self) -> i64 {
        self.nodes.push(TrieNode::default());
        self.nodes.len() as i64 - 1
    }

    fn add_edge_linkage(
        &mut self,
        node1: i64,
        node2: i64,
        marker: bool,
        direction: i32,
        word_end: bool,
        uid: i32,
    ) {
        let rec = self.link_edge(node2, marker, direction, word_end, uid);
        let search_index = if node1 == 0 && direction == FORWARD_EDGE {
            let vec = &self.nodes[0].fwd;
            let mut si = 0;
            while si < vec.len()
                && self.given_greater_than_edge_rec(node2, word_end, uid, vec[si]) == 1
            {
                si += 1;
            }
            si
        } else {
            usize::MAX
        };
        if node1 == 0 && direction == BACKWARD_EDGE && !self.root_back_freelist.is_empty() {
            let ei = self.root_back_freelist.pop().unwrap();
            self.nodes[0].bwd[ei as usize] = rec;
        } else {
            let vec = if direction == FORWARD_EDGE {
                &mut self.nodes[node1 as usize].fwd
            } else {
                &mut self.nodes[node1 as usize].bwd
            };
            if search_index < vec.len() {
                vec.insert(search_index, rec);
            } else {
                vec.push(rec);
            }
        }
        self.num_edges += 1;
    }

    fn add_new_edge(&mut self, node1: i64, node2: i64, marker: bool, word_end: bool, uid: i32) {
        self.add_edge_linkage(node1, node2, marker, FORWARD_EDGE, word_end, uid);
        self.add_edge_linkage(node2, node1, marker, BACKWARD_EDGE, word_end, uid);
    }

    fn kill_edge(&self, r: &mut u64) {
        *r &= !self.letter_mask;
        *r |= self.unicharset_size as i64 as u64;
    }

    fn remove_edge_linkage(
        &mut self,
        node1: i64,
        node2: i64,
        direction: i32,
        word_end: bool,
        uid: i32,
    ) {
        let Some(ei) = self.edge_char_of_dir(node1, node2, direction, word_end, uid) else {
            panic!("Trie::remove_edge_linkage: edge not found");
        };
        if direction == FORWARD_EDGE {
            self.nodes[node1 as usize].fwd.remove(ei);
        } else if node1 == 0 {
            let mut r = self.nodes[0].bwd[ei];
            self.kill_edge(&mut r);
            self.nodes[0].bwd[ei] = r;
            self.root_back_freelist.push(ei as i64);
        } else {
            self.nodes[node1 as usize].bwd.remove(ei);
        }
        self.num_edges -= 1;
    }

    fn remove_edge(&mut self, node1: i64, node2: i64, word_end: bool, uid: i32) {
        self.remove_edge_linkage(node1, node2, FORWARD_EDGE, word_end, uid);
        self.remove_edge_linkage(node2, node1, BACKWARD_EDGE, word_end, uid);
    }

    /// Trie::add_word_ending: `edge` = (node, forward edge index)
    fn add_word_ending(
        &mut self,
        edge: (usize, usize),
        the_next_node: i64,
        marker: bool,
        uid: i32,
    ) {
        let Some(bi) = self.edge_char_of_dir(the_next_node, NO_EDGE, BACKWARD_EDGE, false, uid)
        else {
            panic!("Trie::add_word_ending: backward edge not found");
        };
        let fsb = self.flag_start_bit;
        let bn = the_next_node as usize;
        if marker {
            self.nodes[bn].bwd[bi] |= MARKER_FLAG << fsb;
            self.nodes[edge.0].fwd[edge.1] |= MARKER_FLAG << fsb;
        }
        self.nodes[bn].bwd[bi] |= WERD_END_FLAG << fsb;
        self.nodes[edge.0].fwd[edge.1] |= WERD_END_FLAG << fsb;
    }

    /// Trie::add_word_to_dawg
    pub fn add_word_to_dawg(&mut self, word: &[i32], repetitions: Option<&[bool]>) -> bool {
        if word.is_empty() {
            return false;
        }
        if word.iter().any(|&c| c < 0 || c >= self.unicharset_size) {
            return false;
        }
        let mut last_node = 0i64;
        let mut marker;
        let mut still_finding_chars = true;
        let mut word_end = false;
        let mut i = 0;
        while i < word.len() - 1 {
            let uid = word[i];
            marker = repetitions.is_some_and(|r| r[i]);
            if still_finding_chars {
                match self.edge_char_of_dir(last_node, NO_EDGE, FORWARD_EDGE, word_end, uid) {
                    None => still_finding_chars = false,
                    Some(ei) => {
                        let r = self.nodes[last_node as usize].fwd[ei];
                        if self.next_node_from_edge_rec(r) == 0 {
                            word_end = true;
                            still_finding_chars = false;
                            self.remove_edge(last_node, 0, word_end, uid);
                        } else {
                            if marker {
                                self.nodes[last_node as usize].fwd[ei] |=
                                    MARKER_FLAG << self.flag_start_bit;
                            }
                            last_node = self.next_node_from_edge_rec(r);
                        }
                    }
                }
            }
            if !still_finding_chars {
                let the_next_node = self.new_dawg_node();
                self.add_new_edge(last_node, the_next_node, marker, word_end, uid);
                word_end = false;
                last_node = the_next_node;
            }
            i += 1;
        }
        let uid = word[i];
        marker = repetitions.is_some_and(|r| r[i]);
        let found = if still_finding_chars {
            self.edge_char_of_dir(last_node, NO_EDGE, FORWARD_EDGE, false, uid)
        } else {
            None
        };
        if let Some(ei) = found {
            let nn = self.next_node_from_edge_rec(self.nodes[last_node as usize].fwd[ei]);
            self.add_word_ending((last_node as usize, ei), nn, marker, uid);
        } else {
            self.add_new_edge(last_node, 0, marker, true, uid);
        }
        true
    }

    /// Trie::read_and_add_word_list (RRP_REVERSE_IF_HAS_RTL). `false` = load failure in Tesseract (the dawg is not added).
    pub fn read_and_add_word_list(&mut self, data: &[u8], us: &UnicharsetExt) -> bool {
        let mut words = fgets_lines(data);
        // std::sort(by decreasing length). The order of equal lengths does not change the trie contents
        // (each node has a single edge per letter); a stable sort is sufficient.
        words.sort_by_key(|w| std::cmp::Reverse(w.len()));
        for w in &words {
            let mut ids = us.encode_word(w);
            if ids.is_empty() || ids.contains(&INVALID_UNICHAR_ID) {
                continue;
            }
            if ids.iter().any(|&c| us.is_rtl(c)) {
                // WERD_CHOICE::reverse_and_mirror_unichar_ids
                let n = ids.len();
                for i in 0..n / 2 {
                    let tmp = ids[i];
                    ids[i] = us.mirror(ids[n - 1 - i]);
                    ids[n - 1 - i] = us.mirror(tmp);
                }
                if !n.is_multiple_of(2) {
                    ids[n / 2] = us.mirror(ids[n / 2]);
                }
            }
            if !self.word_in_dawg(&ids) {
                self.add_word_to_dawg(&ids, None);
                if !self.word_in_dawg(&ids) {
                    return false;
                }
            }
        }
        true
    }

    /// Trie::initialize_patterns: adds the pattern-class unichars to the unicharset.
    pub fn initialize_patterns(&mut self, us: &mut UnicharsetExt) {
        let mut ids = [0i32; 6];
        for (k, u) in PATTERN_UNICODES.iter().enumerate() {
            us.unichar_insert(u.as_bytes(), false);
            ids[k] = us.unichar_to_id(u.as_bytes());
        }
        [
            self.alpha_pattern,
            self.digit_pattern,
            self.alphanum_pattern,
            self.punc_pattern,
            self.lower_pattern,
            self.upper_pattern,
        ] = ids;
        self.initialized_patterns = true;
        self.unicharset_size = us.len() as i32;
    }

    fn character_class_to_pattern(&self, ch: u8) -> i32 {
        match ch {
            b'c' => self.alpha_pattern,
            b'd' => self.digit_pattern,
            b'n' => self.alphanum_pattern,
            b'p' => self.punc_pattern,
            b'a' => self.lower_pattern,
            b'A' => self.upper_pattern,
            _ => INVALID_UNICHAR_ID,
        }
    }

    /// Trie::read_pattern_list. Returns: the number of valid patterns (Tesseract prints this only in debug mode).
    pub fn read_pattern_list(&mut self, data: &[u8], us: &UnicharsetExt) -> Result<usize, String> {
        if !self.initialized_patterns {
            return Err("initialize_patterns not called".into());
        }
        let mut count = 0;
        for line in fgets_lines(data) {
            let s = &line[..];
            let at = |p: usize| -> u8 { s.get(p).copied().unwrap_or(0) };
            let mut word: Vec<i32> = vec![];
            let mut reps: Vec<bool> = vec![];
            let mut p = 0usize;
            let mut step = us.step(&s[p.min(s.len())..]);
            let mut failed = false;
            while step > 0 {
                let cur;
                if step == 1 && at(p) == b'\\' {
                    p += 1;
                    if at(p) == b'\\' {
                        cur = us.unichar_to_id(&s[p..(p + step).min(s.len())]);
                    } else {
                        cur = self.character_class_to_pattern(at(p));
                    }
                } else {
                    cur = us.unichar_to_id(&s[p..(p + step).min(s.len())]);
                }
                if cur == INVALID_UNICHAR_ID {
                    failed = true;
                    break;
                }
                word.push(cur);
                reps.push(false);
                p += step;
                step = us.step(&s[p.min(s.len())..]);
                if step == 1 && at(p) == b'\\' && at(p + 1) == b'*' {
                    *reps.last_mut().unwrap() = true;
                    p += 2;
                    step = us.step(&s[p.min(s.len())..]);
                }
            }
            if failed {
                continue;
            }
            if !self.word_in_dawg(&word) {
                self.add_word_to_dawg(&word, Some(&reps));
            }
            count += 1;
        }
        Ok(count)
    }

    pub fn num_nodes(&self) -> usize {
        self.nodes.len()
    }
}
