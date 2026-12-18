// Modified by EVB Viewer: pruned unreachable libstdc++ and MSVC sorts (EVB uses libc++ tie-breaking everywhere).
// Derived from LLVM libc++ (https://libcxx.llvm.org/, as shipped with Xcode 26):
// libcxx/include/__algorithm/sort.h, sift_down.h, pop_heap.h, push_heap.h; Apache License v2.0 with LLVM Exceptions.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 7.

//! Bit-exact imitation of LLVM libc++ `std::sort` for deterministic layout and beam tie-breaking.

/// `std::sort(v.begin(), v.end(), less)` — LLVM libc++ introsort.
#[inline]
pub fn sort<T: Copy>(v: &mut [T], less: impl Fn(&T, &T) -> bool) {
    libcxx::sort(v, &less);
}

/// floor(log2(n)), n > 0
fn log2(n: usize) -> i64 {
    (usize::BITS - 1 - n.leading_zeros()) as i64
}

mod libcxx {
    type C<'a, T> = &'a dyn Fn(&T, &T) -> bool;

    fn sort3<T: Copy>(v: &mut [T], x: usize, y: usize, z: usize, c: C<T>) -> bool {
        if !c(&v[y], &v[x]) {
            if !c(&v[z], &v[y]) {
                return false;
            }
            v.swap(y, z);
            if c(&v[y], &v[x]) {
                v.swap(x, y);
            }
            return true;
        }
        if c(&v[z], &v[y]) {
            v.swap(x, z);
            return true;
        }
        v.swap(x, y);
        if c(&v[z], &v[y]) {
            v.swap(y, z);
        }
        true
    }
    fn sort4<T: Copy>(v: &mut [T], x1: usize, x2: usize, x3: usize, x4: usize, c: C<T>) {
        sort3(v, x1, x2, x3, c);
        if c(&v[x4], &v[x3]) {
            v.swap(x3, x4);
            if c(&v[x3], &v[x2]) {
                v.swap(x2, x3);
                if c(&v[x2], &v[x1]) {
                    v.swap(x1, x2);
                }
            }
        }
    }
    fn sort5<T: Copy>(v: &mut [T], x: [usize; 5], c: C<T>) {
        sort4(v, x[0], x[1], x[2], x[3], c);
        if c(&v[x[4]], &v[x[3]]) {
            v.swap(x[3], x[4]);
            if c(&v[x[3]], &v[x[2]]) {
                v.swap(x[2], x[3]);
                if c(&v[x[2]], &v[x[1]]) {
                    v.swap(x[1], x[2]);
                    if c(&v[x[1]], &v[x[0]]) {
                        v.swap(x[0], x[1]);
                    }
                }
            }
        }
    }
    fn insertion_sort<T: Copy>(v: &mut [T], first: usize, last: usize, c: C<T>) {
        if first == last {
            return;
        }
        for i in first + 1..last {
            let mut j = i - 1;
            if c(&v[i], &v[j]) {
                let t = v[i];
                let mut k = j;
                j = i;
                loop {
                    v[j] = v[k];
                    j = k;
                    if j == first {
                        break;
                    }
                    k -= 1;
                    if !c(&t, &v[k]) {
                        break;
                    }
                }
                v[j] = t;
            }
        }
    }
    fn insertion_sort_unguarded<T: Copy>(v: &mut [T], first: usize, last: usize, c: C<T>) {
        if first == last {
            return;
        }
        for i in first + 1..last {
            let mut j = i - 1;
            if c(&v[i], &v[j]) {
                let t = v[i];
                let mut k = j;
                j = i;
                loop {
                    v[j] = v[k];
                    j = k;
                    k -= 1;
                    if !c(&t, &v[k]) {
                        break;
                    }
                }
                v[j] = t;
            }
        }
    }
    fn insertion_sort_incomplete<T: Copy>(v: &mut [T], first: usize, last: usize, c: C<T>) -> bool {
        match last - first {
            0 | 1 => return true,
            2 => {
                if c(&v[last - 1], &v[first]) {
                    v.swap(first, last - 1);
                }
                return true;
            }
            3 => {
                sort3(v, first, first + 1, last - 1, c);
                return true;
            }
            4 => {
                sort4(v, first, first + 1, first + 2, last - 1, c);
                return true;
            }
            5 => {
                sort5(v, [first, first + 1, first + 2, first + 3, last - 1], c);
                return true;
            }
            _ => {}
        }
        let mut j = first + 2;
        sort3(v, first, first + 1, j, c);
        let mut count = 0;
        let mut i = j + 1;
        while i != last {
            if c(&v[i], &v[j]) {
                let t = v[i];
                let mut k = j;
                j = i;
                loop {
                    v[j] = v[k];
                    j = k;
                    if j == first {
                        break;
                    }
                    k -= 1;
                    if !c(&t, &v[k]) {
                        break;
                    }
                }
                v[j] = t;
                count += 1;
                if count == 8 {
                    return i + 1 == last;
                }
            }
            j = i;
            i += 1;
        }
        true
    }
    fn partition_right<T: Copy>(
        v: &mut [T],
        first0: usize,
        last0: usize,
        c: C<T>,
    ) -> (usize, bool) {
        let begin = first0;
        let pivot = v[first0];
        let mut first = first0;
        let mut last = last0;
        loop {
            first += 1;
            if !c(&v[first], &pivot) {
                break;
            }
        }
        if begin == first - 1 {
            while first < last {
                last -= 1;
                if c(&v[last], &pivot) {
                    break;
                }
            }
        } else {
            loop {
                last -= 1;
                if c(&v[last], &pivot) {
                    break;
                }
            }
        }
        let already = first >= last;
        while first < last {
            v.swap(first, last);
            loop {
                first += 1;
                if !c(&v[first], &pivot) {
                    break;
                }
            }
            loop {
                last -= 1;
                if c(&v[last], &pivot) {
                    break;
                }
            }
        }
        let pp = first - 1;
        if begin != pp {
            v[begin] = v[pp];
        }
        v[pp] = pivot;
        (pp, already)
    }
    fn partition_left<T: Copy>(v: &mut [T], first0: usize, last0: usize, c: C<T>) -> usize {
        let begin = first0;
        let pivot = v[first0];
        let mut first = first0;
        let mut last = last0;
        if c(&pivot, &v[last - 1]) {
            loop {
                first += 1;
                if c(&pivot, &v[first]) {
                    break;
                }
            }
        } else {
            loop {
                first += 1;
                if first >= last || c(&pivot, &v[first]) {
                    break;
                }
            }
        }
        if first < last {
            loop {
                last -= 1;
                if !c(&pivot, &v[last]) {
                    break;
                }
            }
        }
        while first < last {
            v.swap(first, last);
            loop {
                first += 1;
                if c(&pivot, &v[first]) {
                    break;
                }
            }
            loop {
                last -= 1;
                if !c(&pivot, &v[last]) {
                    break;
                }
            }
        }
        let pp = first - 1;
        if begin != pp {
            v[begin] = v[pp];
        }
        v[pp] = pivot;
        first
    }

    /// `__sift_down(first, comp, len, start)` (with relative indices)
    fn sift_down<T: Copy>(v: &mut [T], f: usize, len: usize, start0: usize, c: C<T>) {
        let mut start = start0;
        let mut child = start - f;
        if len < 2 || (len - 2) / 2 < child {
            return;
        }
        child = 2 * child + 1;
        let mut ci = f + child;
        if child + 1 < len && c(&v[ci], &v[ci + 1]) {
            ci += 1;
            child += 1;
        }
        if c(&v[ci], &v[start]) {
            return;
        }
        let top = v[start];
        loop {
            v[start] = v[ci];
            start = ci;
            if (len - 2) / 2 < child {
                break;
            }
            child = 2 * child + 1;
            ci = f + child;
            if child + 1 < len && c(&v[ci], &v[ci + 1]) {
                ci += 1;
                child += 1;
            }
            if c(&v[ci], &top) {
                break;
            }
        }
        v[start] = top;
    }
    pub(super) fn make_heap<T: Copy>(v: &mut [T], f: usize, l: usize, c: C<T>) {
        let n = l - f;
        if n > 1 {
            let mut s = (n - 2) / 2;
            loop {
                sift_down(v, f, n, f + s, c);
                if s == 0 {
                    break;
                }
                s -= 1;
            }
        }
    }
    fn floyd_sift_down<T: Copy>(v: &mut [T], f: usize, len: usize, c: C<T>) -> usize {
        let mut hole = f;
        let mut ci = f;
        let mut child = 0usize;
        loop {
            ci += child + 1;
            child = 2 * child + 1;
            if child + 1 < len && c(&v[ci], &v[ci + 1]) {
                ci += 1;
                child += 1;
            }
            v[hole] = v[ci];
            hole = ci;
            if child > (len - 2) / 2 {
                return hole;
            }
        }
    }
    /// `__sift_up(first, last, comp, len)`
    fn sift_up<T: Copy>(v: &mut [T], f: usize, last0: usize, len0: usize, c: C<T>) {
        if len0 > 1 {
            let mut len = (len0 - 2) / 2;
            let mut ptr = f + len;
            let mut last = last0 - 1;
            if c(&v[ptr], &v[last]) {
                let t = v[last];
                loop {
                    v[last] = v[ptr];
                    last = ptr;
                    if len == 0 {
                        break;
                    }
                    len = (len - 1) / 2;
                    ptr = f + len;
                    if !c(&v[ptr], &t) {
                        break;
                    }
                }
                v[last] = t;
            }
        }
    }
    fn pop_heap<T: Copy>(v: &mut [T], f: usize, last0: usize, len: usize, c: C<T>) {
        if len > 1 {
            let top = v[f];
            let mut hole = floyd_sift_down(v, f, len, c);
            let last = last0 - 1;
            if hole == last {
                v[hole] = top;
            } else {
                v[hole] = v[last];
                hole += 1;
                v[last] = top;
                sift_up(v, f, hole, hole - f, c);
            }
        }
    }
    pub(super) fn sort_heap<T: Copy>(v: &mut [T], f: usize, l: usize, c: C<T>) {
        let mut last = l;
        let mut n = l - f;
        while n > 1 {
            pop_heap(v, f, last, n, c);
            last -= 1;
            n -= 1;
        }
    }

    fn introsort<T: Copy>(
        v: &mut [T],
        mut first: usize,
        mut last: usize,
        c: C<T>,
        mut depth: i64,
        mut leftmost: bool,
    ) {
        const LIMIT: usize = 24;
        const NINTHER: usize = 128;
        loop {
            let len = last - first;
            match len {
                0 | 1 => return,
                2 => {
                    if c(&v[last - 1], &v[first]) {
                        v.swap(first, last - 1);
                    }
                    return;
                }
                3 => {
                    sort3(v, first, first + 1, last - 1, c);
                    return;
                }
                4 => {
                    sort4(v, first, first + 1, first + 2, last - 1, c);
                    return;
                }
                5 => {
                    sort5(v, [first, first + 1, first + 2, first + 3, last - 1], c);
                    return;
                }
                _ => {}
            }
            if len < LIMIT {
                if leftmost {
                    insertion_sort(v, first, last, c);
                } else {
                    insertion_sort_unguarded(v, first, last, c);
                }
                return;
            }
            if depth == 0 {
                // __partial_sort(first, last, last): make_heap + sort_heap
                make_heap(v, first, last, c);
                sort_heap(v, first, last, c);
                return;
            }
            depth -= 1;
            let half = len / 2;
            if len > NINTHER {
                sort3(v, first, first + half, last - 1, c);
                sort3(v, first + 1, first + half - 1, last - 2, c);
                sort3(v, first + 2, first + half + 1, last - 3, c);
                sort3(v, first + half - 1, first + half, first + half + 1, c);
                v.swap(first, first + half);
            } else {
                sort3(v, first + half, first, last - 1, c);
            }
            if !leftmost && !c(&v[first - 1], &v[first]) {
                first = partition_left(v, first, last, c);
                continue;
            }
            let (i, already) = partition_right(v, first, last, c);
            if already {
                let fs = insertion_sort_incomplete(v, first, i, c);
                if insertion_sort_incomplete(v, i + 1, last, c) {
                    if fs {
                        return;
                    }
                    last = i;
                    continue;
                } else if fs {
                    first = i + 1;
                    continue;
                }
            }
            introsort(v, first, i, c, depth, leftmost);
            leftmost = false;
            first = i + 1;
        }
    }

    pub(super) fn sort<T: Copy>(v: &mut [T], c: C<T>) {
        let n = v.len();
        let depth = if n == 0 { 0 } else { 2 * super::log2(n) };
        introsort(v, 0, n, c, depth, true);
    }
}
