// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccutil/elst.h, src/ccutil/elst2.h, src/ccutil/clst.h
//   (C) Copyright 1991, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Bit-exact imitation of Tesseract's embedded-list (ELIST / ELIST2) and cons-list (CLIST) iterators.
//!
//! Tesseract layout analysis results depend on list order in many places (sorts with equal keys,
//! merges with `add_list_after`, where iteration resumes after an extracted element). Therefore
//! the iterator semantics of `elst.h` / `elst2.h` / `clst.h` (after extract `ex_current_was_last`,
//! `ex_current_was_cycle_pt`, `cycled_list` ...) are carried over as they are.
//!
//! Design: elements are kept by index in an arena (e.g. `Vec<BlobNBox>`); the links (`next`/`prev`) and list
//! heads (`last`) are in the same `Links` store. An element is in only one embedded list at a time (as in C++).
//! The iterator carries only state; every operation takes the store as a parameter (multiple
//! iterators can be used together on the same store).
#![allow(dead_code)]

pub const NIL: u32 = u32::MAX;

/// List id (index into `Links::last`).
pub type ListId = u32;

/// Embedded-list link store. If `double == true`, ELIST2 (doubly linked) semantics.
#[derive(Clone, Debug, Default)]
pub struct Links {
    pub next: Vec<u32>,
    pub prev: Vec<u32>,
    pub last: Vec<u32>,
    pub double: bool,
}

impl Links {
    pub fn new(double: bool) -> Links {
        Links {
            next: Vec::new(),
            prev: Vec::new(),
            last: Vec::new(),
            double,
        }
    }
    /// New (unlinked) element slot; must have the same index as the element added to the arena.
    pub fn add_elem(&mut self) -> u32 {
        self.next.push(NIL);
        self.prev.push(NIL);
        (self.next.len() - 1) as u32
    }
    /// Open slots up to the arena element count.
    pub fn ensure(&mut self, n: usize) {
        while self.next.len() < n {
            self.add_elem();
        }
    }
    pub fn new_list(&mut self) -> ListId {
        self.last.push(NIL);
        (self.last.len() - 1) as ListId
    }
    #[inline]
    pub fn empty(&self, l: ListId) -> bool {
        self.last[l as usize] == NIL
    }
    #[inline]
    pub fn first(&self, l: ListId) -> u32 {
        let last = self.last[l as usize];
        if last == NIL {
            NIL
        } else {
            self.next[last as usize]
        }
    }
    #[inline]
    pub fn last_of(&self, l: ListId) -> u32 {
        self.last[l as usize]
    }
    pub fn singleton(&self, l: ListId) -> bool {
        let last = self.last[l as usize];
        last != NIL && self.next[last as usize] == last
    }
    pub fn length(&self, l: ListId) -> i32 {
        let last = self.last[l as usize];
        if last == NIL {
            return 0;
        }
        let mut c = 1;
        let mut it = self.next[last as usize];
        while it != last {
            c += 1;
            it = self.next[it as usize];
        }
        c
    }
    /// List elements from start to end (read-only convenience).
    pub fn ids(&self, l: ListId) -> Vec<u32> {
        let mut v = Vec::new();
        let last = self.last[l as usize];
        if last == NIL {
            return v;
        }
        let mut it = self.next[last as usize];
        loop {
            v.push(it);
            if it == last {
                break;
            }
            it = self.next[it as usize];
        }
        v
    }
    /// Empties the list (the elements are left unlinked; in C++ they would be deleted).
    pub fn clear(&mut self, l: ListId) {
        for id in self.ids(l) {
            self.next[id as usize] = NIL;
            self.prev[id as usize] = NIL;
        }
        self.last[l as usize] = NIL;
    }
    /// `ELIST::sort`: elements are extracted, sorted with libc++ `std::sort` (cmp(a,b) < 0) and appended.
    pub fn sort(&mut self, l: ListId, cmp: impl Fn(u32, u32) -> i32) {
        let count = self.length(l);
        if count > 0 {
            let mut base = Vec::with_capacity(count as usize);
            let mut it = EIt::new(self, l);
            it.mark_cycle_pt();
            while !it.cycled_list(self) {
                base.push(it.extract(self));
                it.forward(self);
            }
            super::sort::sort(&mut base, |&a, &b| cmp(a, b) < 0);
            for c in base {
                it.add_to_end(self, c);
            }
        }
    }
    /// Appends to the end of the list (with a new iterator using `add_to_end`).
    pub fn push_back(&mut self, l: ListId, e: u32) {
        let mut it = EIt::new(self, l);
        it.add_to_end(self, e);
    }
    /// `add_sorted_and_find` (ELIST): returns the added element or (if unique and equal) the existing one.
    pub fn add_sorted_and_find(
        &mut self,
        l: ListId,
        cmp: impl Fn(u32, u32) -> i32,
        unique: bool,
        new_link: u32,
    ) -> u32 {
        let last = self.last[l as usize];
        if last == NIL || cmp(last, new_link) < 0 {
            if last == NIL {
                self.next[new_link as usize] = new_link;
                self.prev[new_link as usize] = new_link;
            } else {
                let first = self.next[last as usize];
                self.next[new_link as usize] = first;
                self.next[last as usize] = new_link;
                if self.double {
                    self.prev[new_link as usize] = last;
                    self.prev[first as usize] = new_link;
                }
            }
            self.last[l as usize] = new_link;
        } else {
            let mut it = EIt::new(self, l);
            it.mark_cycle_pt();
            while !it.cycled_list(self) {
                let link = it.data();
                let c = cmp(link, new_link);
                if c > 0 {
                    break;
                } else if unique && c == 0 {
                    return link;
                }
                it.forward(self);
            }
            if it.cycled_list(self) {
                it.add_to_end(self, new_link);
            } else {
                it.add_before_then_move(self, new_link);
            }
        }
        new_link
    }
    /// Moves all elements of another list to the end of this list (`it.move_to_last(); it.add_list_after`).
    pub fn append_list(&mut self, dst: ListId, src: ListId) {
        let mut it = EIt::new(self, dst);
        it.move_to_last(self);
        it.add_list_after(self, src);
    }
}

/// ELIST_ITERATOR / ELIST2_ITERATOR state.
#[derive(Clone, Copy, Debug)]
pub struct EIt {
    pub list: ListId,
    prev: u32,
    current: u32,
    next: u32,
    cycle_pt: u32,
    ex_current_was_last: bool,
    ex_current_was_cycle_pt: bool,
    started_cycling: bool,
}

impl EIt {
    /// Iterator not yet attached to a list (C++ default constructor)
    pub fn dangling() -> EIt {
        EIt {
            list: NIL,
            prev: NIL,
            current: NIL,
            next: NIL,
            cycle_pt: NIL,
            ex_current_was_last: false,
            ex_current_was_cycle_pt: false,
            started_cycling: false,
        }
    }
    pub fn new(s: &Links, l: ListId) -> EIt {
        let mut it = EIt {
            list: l,
            prev: NIL,
            current: NIL,
            next: NIL,
            cycle_pt: NIL,
            ex_current_was_last: false,
            ex_current_was_cycle_pt: false,
            started_cycling: false,
        };
        it.set_to_list(s, l);
        it
    }
    pub fn set_to_list(&mut self, s: &Links, l: ListId) {
        self.list = l;
        self.prev = s.last[l as usize];
        self.current = s.first(l);
        self.next = if self.current != NIL {
            s.next[self.current as usize]
        } else {
            NIL
        };
        self.cycle_pt = NIL;
        self.started_cycling = false;
        self.ex_current_was_last = false;
        self.ex_current_was_cycle_pt = false;
    }
    #[inline]
    fn lastp(&self, s: &Links) -> u32 {
        s.last[self.list as usize]
    }
    #[inline]
    fn set_last(&self, s: &mut Links, v: u32) {
        s.last[self.list as usize] = v;
    }
    #[inline]
    fn link(s: &mut Links, a: u32, b: u32) {
        // a->next = b (and b->prev = a when doubly linked)
        s.next[a as usize] = b;
        if s.double {
            s.prev[b as usize] = a;
        }
    }

    #[inline]
    pub fn data(&self) -> u32 {
        debug_assert!(self.current != NIL, "EIt::data: current is NIL");
        self.current
    }
    #[inline]
    pub fn current(&self) -> u32 {
        self.current
    }
    pub fn empty(&self, s: &Links) -> bool {
        s.empty(self.list)
    }
    pub fn length(&self, s: &Links) -> i32 {
        s.length(self.list)
    }
    pub fn current_extracted(&self) -> bool {
        self.current == NIL
    }

    pub fn add_after_then_move(&mut self, s: &mut Links, e: u32) {
        if s.empty(self.list) {
            Self::link(s, e, e);
            self.set_last(s, e);
            self.prev = e;
            self.next = e;
        } else {
            Self::link(s, e, self.next);
            if self.current != NIL {
                Self::link(s, self.current, e);
                self.prev = self.current;
                if self.current == self.lastp(s) {
                    self.set_last(s, e);
                }
            } else {
                Self::link(s, self.prev, e);
                if self.ex_current_was_last {
                    self.set_last(s, e);
                }
                if self.ex_current_was_cycle_pt {
                    self.cycle_pt = e;
                }
            }
        }
        self.current = e;
    }

    pub fn add_after_stay_put(&mut self, s: &mut Links, e: u32) {
        if s.empty(self.list) {
            Self::link(s, e, e);
            self.set_last(s, e);
            self.prev = e;
            self.next = e;
            self.ex_current_was_last = false;
            self.current = NIL;
        } else {
            Self::link(s, e, self.next);
            if self.current != NIL {
                Self::link(s, self.current, e);
                if self.prev == self.current {
                    self.prev = e;
                }
                if self.current == self.lastp(s) {
                    self.set_last(s, e);
                }
            } else {
                Self::link(s, self.prev, e);
                if self.ex_current_was_last {
                    self.set_last(s, e);
                    self.ex_current_was_last = false;
                }
            }
            self.next = e;
        }
    }

    pub fn add_before_then_move(&mut self, s: &mut Links, e: u32) {
        if s.empty(self.list) {
            Self::link(s, e, e);
            self.set_last(s, e);
            self.prev = e;
            self.next = e;
        } else {
            Self::link(s, self.prev, e);
            if self.current != NIL {
                Self::link(s, e, self.current);
                self.next = self.current;
            } else {
                Self::link(s, e, self.next);
                if self.ex_current_was_last {
                    self.set_last(s, e);
                }
                if self.ex_current_was_cycle_pt {
                    self.cycle_pt = e;
                }
            }
        }
        self.current = e;
    }

    pub fn add_before_stay_put(&mut self, s: &mut Links, e: u32) {
        if s.empty(self.list) {
            Self::link(s, e, e);
            self.set_last(s, e);
            self.prev = e;
            self.next = e;
            self.ex_current_was_last = true;
            self.current = NIL;
        } else {
            Self::link(s, self.prev, e);
            if self.current != NIL {
                Self::link(s, e, self.current);
                if self.next == self.current {
                    self.next = e;
                }
            } else {
                Self::link(s, e, self.next);
                if self.ex_current_was_last {
                    self.set_last(s, e);
                }
            }
            self.prev = e;
        }
    }

    /// `add_list_after`: inserts the `src` list (in the same store) after the current position; `src` is emptied.
    pub fn add_list_after(&mut self, s: &mut Links, src: ListId) {
        if s.empty(src) {
            return;
        }
        let src_last = s.last[src as usize];
        let src_first = s.next[src_last as usize];
        if s.empty(self.list) {
            self.set_last(s, src_last);
            self.prev = src_last;
            self.next = src_first;
            self.ex_current_was_last = true;
            self.current = NIL;
        } else if self.current != NIL {
            Self::link(s, self.current, src_first);
            if self.current == self.lastp(s) {
                self.set_last(s, src_last);
            }
            Self::link(s, src_last, self.next);
            self.next = s.next[self.current as usize];
        } else {
            Self::link(s, self.prev, src_first);
            if self.ex_current_was_last {
                self.set_last(s, src_last);
                self.ex_current_was_last = false;
            }
            Self::link(s, src_last, self.next);
            self.next = s.next[self.prev as usize];
        }
        s.last[src as usize] = NIL;
    }

    /// `add_list_before`: inserts the `src` list before the current position and moves to the first inserted one.
    pub fn add_list_before(&mut self, s: &mut Links, src: ListId) {
        if s.empty(src) {
            return;
        }
        let src_last = s.last[src as usize];
        let src_first = s.next[src_last as usize];
        if s.empty(self.list) {
            self.set_last(s, src_last);
            self.prev = src_last;
            self.current = src_first;
            self.next = s.next[self.current as usize];
            self.ex_current_was_last = false;
        } else {
            Self::link(s, self.prev, src_first);
            if self.current != NIL {
                Self::link(s, src_last, self.current);
            } else {
                Self::link(s, src_last, self.next);
                if self.ex_current_was_last {
                    self.set_last(s, src_last);
                }
                if self.ex_current_was_cycle_pt {
                    self.cycle_pt = s.next[self.prev as usize];
                }
            }
            self.current = s.next[self.prev as usize];
            self.next = s.next[self.current as usize];
        }
        s.last[src as usize] = NIL;
    }

    /// `data_relative(offset)`
    pub fn data_relative(&self, s: &Links, offset: i32) -> u32 {
        if offset < 0 {
            if !s.double || offset == -1 {
                // ELIST supports only -1: prev
                if offset == -1 {
                    return self.prev;
                }
            }
            let mut ptr = if self.current != NIL {
                self.current
            } else {
                self.next
            };
            let mut o = offset;
            while o < 0 {
                ptr = s.prev[ptr as usize];
                o += 1;
            }
            ptr
        } else {
            let mut ptr = if self.current != NIL {
                self.current
            } else {
                self.prev
            };
            let mut o = offset;
            while o > 0 {
                ptr = s.next[ptr as usize];
                o -= 1;
            }
            ptr
        }
    }

    pub fn forward(&mut self, s: &Links) -> u32 {
        if s.empty(self.list) {
            return NIL;
        }
        if self.current != NIL {
            self.prev = self.current;
            self.started_cycling = true;
            self.current = s.next[self.current as usize];
        } else {
            if self.ex_current_was_cycle_pt {
                self.cycle_pt = self.next;
            }
            self.current = self.next;
        }
        self.next = s.next[self.current as usize];
        self.current
    }

    /// ELIST2 only.
    pub fn backward(&mut self, s: &Links) -> u32 {
        debug_assert!(s.double);
        if s.empty(self.list) {
            return NIL;
        }
        if self.current != NIL {
            self.next = self.current;
            self.started_cycling = true;
            self.current = s.prev[self.current as usize];
        } else {
            if self.ex_current_was_cycle_pt {
                self.cycle_pt = self.prev;
            }
            self.current = self.prev;
        }
        self.prev = s.prev[self.current as usize];
        self.current
    }

    pub fn extract(&mut self, s: &mut Links) -> u32 {
        debug_assert!(self.current != NIL, "EIt::extract: current is NIL");
        if s.singleton(self.list) {
            self.prev = NIL;
            self.next = NIL;
            self.set_last(s, NIL);
        } else {
            Self::link(s, self.prev, self.next);
            self.ex_current_was_last = self.current == self.lastp(s);
            if self.ex_current_was_last {
                self.set_last(s, self.prev);
            }
        }
        self.ex_current_was_cycle_pt = self.current == self.cycle_pt;
        let e = self.current;
        s.next[e as usize] = NIL;
        s.prev[e as usize] = NIL;
        self.current = NIL;
        e
    }

    pub fn move_to_first(&mut self, s: &Links) -> u32 {
        self.current = s.first(self.list);
        self.prev = s.last[self.list as usize];
        self.next = if self.current != NIL {
            s.next[self.current as usize]
        } else {
            NIL
        };
        self.current
    }

    pub fn move_to_last(&mut self, s: &Links) -> u32 {
        if s.double {
            self.current = s.last[self.list as usize];
            self.prev = if self.current != NIL {
                s.prev[self.current as usize]
            } else {
                NIL
            };
            self.next = if self.current != NIL {
                s.next[self.current as usize]
            } else {
                NIL
            };
        } else {
            while self.current != s.last[self.list as usize] {
                self.forward(s);
            }
        }
        self.current
    }

    pub fn mark_cycle_pt(&mut self) {
        if self.current != NIL {
            self.cycle_pt = self.current;
        } else {
            self.ex_current_was_cycle_pt = true;
        }
        self.started_cycling = false;
    }

    pub fn at_first(&self, s: &Links) -> bool {
        let last = s.last[self.list as usize];
        last == NIL
            || self.current == s.first(self.list)
            || (self.current == NIL && self.prev == last && !self.ex_current_was_last)
    }

    pub fn at_last(&self, s: &Links) -> bool {
        let last = s.last[self.list as usize];
        last == NIL
            || self.current == last
            || (self.current == NIL && self.prev == last && self.ex_current_was_last)
    }

    pub fn cycled_list(&self, s: &Links) -> bool {
        s.empty(self.list) || (self.current == self.cycle_pt && self.started_cycling)
    }

    pub fn add_to_end(&mut self, s: &mut Links, e: u32) {
        if self.at_last(s) {
            self.add_after_stay_put(s, e);
        } else if self.at_first(s) {
            self.add_before_stay_put(s, e);
            self.set_last(s, e);
        } else {
            let last = self.lastp(s);
            let first = s.next[last as usize];
            Self::link(s, e, first);
            Self::link(s, last, e);
            self.set_last(s, e);
        }
    }

    /// `sort` (iterator): sorts the list and moves to the start.
    pub fn sort(&mut self, s: &mut Links, cmp: impl Fn(u32, u32) -> i32) {
        s.sort(self.list, cmp);
        self.move_to_first(s);
    }

    /// `exchange`: swaps the current elements of two iterators (may be in different lists).
    pub fn exchange(&mut self, s: &mut Links, o: &mut EIt) {
        if s.empty(self.list) || s.empty(o.list) || self.current == o.current {
            return;
        }
        assert!(
            self.current != NIL && o.current != NIL,
            "cannot swap deleted elements"
        );
        let d = s.double;
        if self.next == o.current || o.next == self.current {
            if self.next == o.current && o.next == self.current {
                self.prev = self.current;
                self.next = self.current;
                o.prev = o.current;
                o.next = o.current;
            } else if o.next == self.current {
                s.next[o.prev as usize] = self.current;
                s.next[o.current as usize] = self.next;
                s.next[self.current as usize] = o.current;
                if d {
                    s.prev[o.current as usize] = self.current;
                    s.prev[self.current as usize] = o.prev;
                    s.prev[self.next as usize] = o.current;
                }
                o.next = o.current;
                self.prev = self.current;
            } else {
                s.next[self.prev as usize] = o.current;
                s.next[self.current as usize] = o.next;
                s.next[o.current as usize] = self.current;
                if d {
                    s.prev[self.current as usize] = o.current;
                    s.prev[o.current as usize] = self.prev;
                    s.prev[o.next as usize] = self.current;
                }
                self.next = self.current;
                o.prev = o.current;
            }
        } else {
            s.next[self.prev as usize] = o.current;
            s.next[self.current as usize] = o.next;
            s.next[o.prev as usize] = self.current;
            s.next[o.current as usize] = self.next;
            if d {
                s.prev[o.current as usize] = self.prev;
                s.prev[o.next as usize] = self.current;
                s.prev[self.current as usize] = o.prev;
                s.prev[self.next as usize] = o.current;
            }
        }
        if s.last[self.list as usize] == self.current {
            s.last[self.list as usize] = o.current;
        }
        if s.last[o.list as usize] == o.current {
            s.last[o.list as usize] = self.current;
        }
        if self.current == self.cycle_pt {
            self.cycle_pt = o.cycle_pt;
        }
        if o.current == o.cycle_pt {
            o.cycle_pt = self.cycle_pt;
        }
        std::mem::swap(&mut self.current, &mut o.current);
    }
}

/// CLIST (cons list): each cell carries one data id; the same data can be in several lists.
#[derive(Clone, Debug, Default)]
pub struct CLinks {
    pub l: Links,
    pub data: Vec<u32>,
    /// deleted cells (reuse)
    free: Vec<u32>,
}

impl CLinks {
    pub fn new() -> CLinks {
        CLinks {
            l: Links::new(false),
            data: Vec::new(),
            free: Vec::new(),
        }
    }
    pub fn new_list(&mut self) -> ListId {
        self.l.new_list()
    }
    fn cell(&mut self, d: u32) -> u32 {
        // Deleted cells are not reused: in C++ the address of a deleted cons cell never comes back;
        // so that ids held by old iterators do not get mixed up with new cells.
        let c = self.l.add_elem();
        self.data.push(d);
        c
    }
    pub fn empty(&self, l: ListId) -> bool {
        self.l.empty(l)
    }
    pub fn length(&self, l: ListId) -> i32 {
        self.l.length(l)
    }
    pub fn singleton(&self, l: ListId) -> bool {
        self.l.singleton(l)
    }
    /// Data ids from start to end.
    pub fn items(&self, l: ListId) -> Vec<u32> {
        self.l
            .ids(l)
            .into_iter()
            .map(|c| self.data[c as usize])
            .collect()
    }
    pub fn first_data(&self, l: ListId) -> u32 {
        let c = self.l.first(l);
        if c == NIL { NIL } else { self.data[c as usize] }
    }
    pub fn last_data(&self, l: ListId) -> u32 {
        let c = self.l.last_of(l);
        if c == NIL { NIL } else { self.data[c as usize] }
    }
    /// `shallow_clear`
    pub fn clear(&mut self, l: ListId) {
        let cells = self.l.ids(l);
        self.l.clear(l);
        self.free.extend(cells);
    }
    /// `add_to_end` (with a new iterator)
    pub fn push_back(&mut self, l: ListId, d: u32) {
        let c = self.cell(d);
        let mut it = EIt::new(&self.l, l);
        it.add_to_end(&mut self.l, c);
    }
    /// `CLIST::sort`
    pub fn sort(&mut self, l: ListId, cmp: impl Fn(u32, u32) -> i32) {
        let data = &self.data;
        let mut cells = Vec::new();
        {
            // extract the cells, sort by data, re-insert
            let mut it = EIt::new(&self.l, l);
            it.mark_cycle_pt();
            while !it.cycled_list(&self.l) {
                cells.push(it.extract(&mut self.l));
                it.forward(&self.l);
            }
            super::sort::sort(&mut cells, |&a, &b| {
                cmp(data[a as usize], data[b as usize]) < 0
            });
            for c in cells.iter() {
                it.add_to_end(&mut self.l, *c);
            }
        }
    }
    /// `CLIST::add_sorted` (unique: does not insert if the same data id already exists). True if inserted.
    pub fn add_sorted(
        &mut self,
        l: ListId,
        cmp: impl Fn(u32, u32) -> i32,
        unique: bool,
        new_data: u32,
    ) -> bool {
        let last = self.l.last_of(l);
        if last == NIL || cmp(self.data[last as usize], new_data) < 0 {
            let c = self.cell(new_data);
            if last == NIL {
                self.l.next[c as usize] = c;
            } else {
                self.l.next[c as usize] = self.l.next[last as usize];
                self.l.next[last as usize] = c;
            }
            self.l.last[l as usize] = c;
            true
        } else if !unique || self.data[last as usize] != new_data {
            let mut it = EIt::new(&self.l, l);
            it.mark_cycle_pt();
            while !it.cycled_list(&self.l) {
                let d = self.data[it.data() as usize];
                if d == new_data && unique {
                    return false;
                }
                if cmp(d, new_data) > 0 {
                    break;
                }
                it.forward(&self.l);
            }
            let c = self.cell(new_data);
            if it.cycled_list(&self.l) {
                it.add_to_end(&mut self.l, c);
            } else {
                it.add_before_then_move(&mut self.l, c);
            }
            true
        } else {
            false
        }
    }
    /// Helpers for inserting cells through the iterator.
    pub fn it(&self, l: ListId) -> EIt {
        EIt::new(&self.l, l)
    }
    pub fn it_data(&self, it: &EIt) -> u32 {
        self.data[it.data() as usize]
    }
    pub fn add_after_then_move(&mut self, it: &mut EIt, d: u32) {
        let c = self.cell(d);
        it.add_after_then_move(&mut self.l, c);
    }
    pub fn add_before_then_move(&mut self, it: &mut EIt, d: u32) {
        let c = self.cell(d);
        it.add_before_then_move(&mut self.l, c);
    }
    pub fn add_after_stay_put(&mut self, it: &mut EIt, d: u32) {
        let c = self.cell(d);
        it.add_after_stay_put(&mut self.l, c);
    }
    pub fn add_before_stay_put(&mut self, it: &mut EIt, d: u32) {
        let c = self.cell(d);
        it.add_before_stay_put(&mut self.l, c);
    }
    pub fn add_to_end_it(&mut self, it: &mut EIt, d: u32) {
        let c = self.cell(d);
        it.add_to_end(&mut self.l, c);
    }
    /// Extracts the current cell and returns its data id.
    pub fn extract(&mut self, it: &mut EIt) -> u32 {
        let c = it.extract(&mut self.l);
        self.free.push(c);
        self.data[c as usize]
    }
}
