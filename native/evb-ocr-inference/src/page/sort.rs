// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from LLVM libc++ (https://libcxx.llvm.org/, as shipped with Xcode 26),
// Apache License v2.0 with LLVM Exceptions: libcxx/include/__algorithm/sort.h,
// libcxx/include/__algorithm/nth_element.h
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 7.

//! Bit-exact imitations of the libc++ (Xcode 26) sorting algorithms: `std::sort` (dispatched to the
//! implementation in textord) and `std::nth_element`. In Tesseract the order of equal-key elements (e.g. the
//! `DetLineFit::ConstrainedFit` median point) depends on these algorithms.

/// `std::sort(first, last, comp)` (libc++; branchy path).
pub fn sort<T: Copy>(v: &mut [T], less: impl Fn(&T, &T) -> bool) {
    crate::cxxsort::sort(v, less)
}

fn sort3<T>(v: &mut [T], x: usize, y: usize, z: usize, c: &impl Fn(&T, &T) -> bool) -> bool {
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

fn selection_sort<T>(v: &mut [T], mut first: usize, last: usize, c: &impl Fn(&T, &T) -> bool) {
    let lm1 = last - 1;
    while first != lm1 {
        // __min_element: first smallest
        let mut m = first;
        for k in first + 1..last {
            if c(&v[k], &v[m]) {
                m = k;
            }
        }
        if m != first {
            v.swap(first, m);
        }
        first += 1;
    }
}

/// `std::nth_element(first, first + nth, last, comp)` (libc++ `__nth_element`; if the platform is not libc++,
/// `crate::cxxsort::nth_element_with` — libstdc++ / MSVC).
pub fn nth_element<T: Copy>(v: &mut [T], nth: usize, c: impl Fn(&T, &T) -> bool) {
    if crate::cxxsort::STL != crate::cxxsort::Stl::Libcxx {
        return crate::cxxsort::nth_element_with(crate::cxxsort::STL, v, nth, c);
    }
    let c = &c;
    let (mut first, mut last) = (0usize, v.len());
    const LIMIT: usize = 7;
    loop {
        if nth == last {
            return;
        }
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
            _ => {}
        }
        if len <= LIMIT {
            selection_sort(v, first, last, c);
            return;
        }
        let mut m = first + len / 2;
        let lm1 = last - 1;
        let mut n_swaps = sort3(v, first, m, lm1, c) as u32;
        let mut i = first;
        let mut j = lm1;
        if !c(&v[i], &v[m]) {
            // __nth_element_find_guard
            let found = loop {
                j -= 1;
                if i == j {
                    break false;
                }
                if c(&v[j], &v[m]) {
                    break true;
                }
            };
            if found {
                v.swap(i, j);
                n_swaps += 1;
            } else {
                i += 1;
                j = last;
                j -= 1;
                if !c(&v[first], &v[j]) {
                    loop {
                        if i == j {
                            return;
                        } else if c(&v[first], &v[i]) {
                            v.swap(i, j);
                            n_swaps += 1;
                            i += 1;
                            break;
                        }
                        i += 1;
                    }
                }
                if i == j {
                    return;
                }
                loop {
                    while !c(&v[first], &v[i]) {
                        i += 1;
                    }
                    loop {
                        j -= 1;
                        if !c(&v[first], &v[j]) {
                            break;
                        }
                    }
                    if i >= j {
                        break;
                    }
                    v.swap(i, j);
                    n_swaps += 1;
                    i += 1;
                }
                let _ = n_swaps;
                if nth < i {
                    return;
                }
                first = i;
                continue;
            }
        }
        i += 1;
        if i < j {
            loop {
                while c(&v[i], &v[m]) {
                    i += 1;
                }
                loop {
                    j -= 1;
                    if c(&v[j], &v[m]) {
                        break;
                    }
                }
                if i >= j {
                    break;
                }
                v.swap(i, j);
                n_swaps += 1;
                if m == i {
                    m = j;
                }
                i += 1;
            }
        }
        if i != m && c(&v[m], &v[i]) {
            v.swap(i, m);
            n_swaps += 1;
        }
        if nth == i {
            return;
        }
        if n_swaps == 0 {
            if nth < i {
                let (mut jj, mut mm) = (first, first);
                let sorted = loop {
                    jj += 1;
                    if jj == i {
                        break true;
                    }
                    if c(&v[jj], &v[mm]) {
                        break false;
                    }
                    mm = jj;
                };
                if sorted {
                    return;
                }
            } else {
                let (mut jj, mut mm) = (i, i);
                let sorted = loop {
                    jj += 1;
                    if jj == last {
                        break true;
                    }
                    if c(&v[jj], &v[mm]) {
                        break false;
                    }
                    mm = jj;
                };
                if sorted {
                    return;
                }
            }
        }
        if nth < i {
            last = i;
        } else {
            i += 1;
            first = i;
        }
    }
}
