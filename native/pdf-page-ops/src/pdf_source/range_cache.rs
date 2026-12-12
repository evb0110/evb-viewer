//! Bounded LRU byte-range cache for `ByteSource`.
//!
//! Coalesces overlapping and repeated range reads (such as `startxref` tail
//! reads followed by `xref`, object-header windows, `endstream` probes, and
//! small streams) without speculative read-ahead past the caller's requested
//! interval, preserving all sparse-loading non-overlap guarantees.

use std::cell::RefCell;
use std::io::{self, Write};

use super::ByteSource;

/// Maximum total bytes retained across all cached spans.
pub(crate) const RANGE_CACHE_MAX_BYTES: usize = 256 * 1024;
/// Maximum number of cached spans retained at once.
pub(crate) const RANGE_CACHE_MAX_SPANS: usize = 64;
/// Largest single span admitted into the cache (matches `TAIL_BYTES` = 64 KiB
/// so the terminal xref window is cached while multi-hundred-KiB image streams
/// do not evict metadata).
pub(crate) const RANGE_CACHE_MAX_SINGLE_SPAN_BYTES: usize = 64 * 1024;
/// The bytes, spans and largest span a viewer session keeps across requests:
/// its page tree, fonts and small streams outlive one page read.
pub(crate) const SESSION_RANGE_CACHE_MAX_BYTES: usize = 2 * 1024 * 1024;
const SESSION_RANGE_CACHE_MAX_SPANS: usize = 256;
const SESSION_RANGE_CACHE_MAX_SINGLE_SPAN_BYTES: usize = 128 * 1024;
/// Minimum interior cache hit worth splitting a host read into multiple calls.
const READ_SPLIT_MIN_SAVINGS: usize = 8 * 1024;

struct CachedSpan {
    start: u64,
    data: Vec<u8>,
    tick: u64,
}

impl CachedSpan {
    fn end(&self) -> u64 {
        self.start.saturating_add(self.data.len() as u64)
    }
}

#[derive(Clone, Copy)]
struct RangeCacheLimits {
    max_bytes: usize,
    max_spans: usize,
    max_single_span_bytes: usize,
}

struct RangeCache {
    spans: Vec<CachedSpan>,
    total_bytes: usize,
    tick: u64,
    limits: RangeCacheLimits,
}

impl RangeCache {
    fn new(limits: RangeCacheLimits) -> Self {
        Self {
            spans: Vec::new(),
            total_bytes: 0,
            tick: 0,
            limits,
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn read_cached_prefix(&mut self, offset: u64, max_len: usize) -> Option<Vec<u8>> {
        if max_len == 0 || self.spans.is_empty() {
            return None;
        }
        let mut cursor = offset;
        let mut out: Option<Vec<u8>> = None;
        let tick = self.next_tick();

        while out.as_ref().map_or(0, Vec::len) < max_len {
            let Some(span) = self
                .spans
                .iter_mut()
                .filter(|span| span.start <= cursor && cursor < span.end())
                .max_by_key(|span| span.end())
            else {
                break;
            };
            span.tick = tick;
            let rel = (cursor - span.start) as usize;
            let current_len = out.as_ref().map_or(0, Vec::len);
            let take = (span.data.len() - rel).min(max_len - current_len);
            let buf = out.get_or_insert_with(|| Vec::with_capacity(take));
            buf.extend_from_slice(&span.data[rel..rel + take]);
            cursor = cursor.saturating_add(take as u64);
        }
        out
    }

    /// Copies every cached byte overlapping `[offset, offset + buffer.len())`
    /// into `buffer` and returns the sorted uncovered sub-ranges in buffer
    /// coordinates.
    fn fill_from_cache(&mut self, offset: u64, buffer: &mut [u8]) -> Vec<(usize, usize)> {
        let len = buffer.len();
        if len == 0 {
            return Vec::new();
        }
        let Some(req_end) = offset.checked_add(len as u64) else {
            return vec![(0, len)];
        };
        if self.spans.is_empty() {
            return vec![(0, len)];
        }

        let tick = self.next_tick();
        let mut covered: Vec<(usize, usize)> = Vec::new();
        for span in &mut self.spans {
            let s_end = span.end();
            if span.start >= req_end || s_end <= offset {
                continue;
            }
            let overlap_start = span.start.max(offset);
            let overlap_end = s_end.min(req_end);
            let src_start = (overlap_start - span.start) as usize;
            let dst_start = (overlap_start - offset) as usize;
            let copy_len = (overlap_end - overlap_start) as usize;
            buffer[dst_start..dst_start + copy_len]
                .copy_from_slice(&span.data[src_start..src_start + copy_len]);
            span.tick = tick;
            covered.push((dst_start, dst_start + copy_len));
            if dst_start == 0 && copy_len == len {
                return Vec::new();
            }
        }

        if covered.is_empty() {
            return vec![(0, len)];
        }
        covered.sort_unstable_by_key(|&(s, _)| s);

        let mut gaps = Vec::new();
        let mut cursor = 0usize;
        for (c_start, c_end) in covered {
            if c_start > cursor {
                gaps.push((cursor, c_start));
            }
            if c_end > cursor {
                cursor = c_end;
            }
        }
        if cursor < len {
            gaps.push((cursor, len));
        }
        gaps
    }

    fn insert(&mut self, start: u64, bytes: &[u8]) {
        if bytes.is_empty() || bytes.len() > self.limits.max_single_span_bytes {
            return;
        }
        let Some(end) = start.checked_add(bytes.len() as u64) else {
            return;
        };
        let tick = self.next_tick();

        // Check whether an existing span already covers `[start, end)`.
        for span in &mut self.spans {
            if span.start <= start && span.end() >= end {
                span.tick = tick;
                return;
            }
        }

        // Collect overlapping or directly adjacent spans.
        let mut merged_start = start;
        let mut merged_end = end;
        let mut overlapping_indices = Vec::new();
        for (idx, span) in self.spans.iter().enumerate() {
            let s_end = span.end();
            if span.start <= end && s_end >= start {
                overlapping_indices.push(idx);
                merged_start = merged_start.min(span.start);
                merged_end = merged_end.max(s_end);
            }
        }

        let merged_len =
            usize::try_from(merged_end.saturating_sub(merged_start)).unwrap_or(usize::MAX);
        if !overlapping_indices.is_empty() && merged_len <= self.limits.max_single_span_bytes {
            let mut combined = vec![0u8; merged_len];
            for &idx in &overlapping_indices {
                let span = &self.spans[idx];
                let dst = (span.start - merged_start) as usize;
                combined[dst..dst + span.data.len()].copy_from_slice(&span.data);
            }
            let new_dst = (start - merged_start) as usize;
            combined[new_dst..new_dst + bytes.len()].copy_from_slice(bytes);

            for &idx in overlapping_indices.iter().rev() {
                let removed = self.spans.swap_remove(idx);
                self.total_bytes -= removed.data.len();
            }
            self.total_bytes += combined.len();
            self.spans.push(CachedSpan {
                start: merged_start,
                data: combined,
                tick,
            });
        } else {
            if !overlapping_indices.is_empty() {
                // Remove spans strictly covered by the new span so we don't
                // retain redundant duplicates when a merge exceeds the 64 KiB cap.
                let mut idx = 0;
                while idx < self.spans.len() {
                    if self.spans[idx].start >= start && self.spans[idx].end() <= end {
                        let removed = self.spans.swap_remove(idx);
                        self.total_bytes -= removed.data.len();
                    } else {
                        idx += 1;
                    }
                }
            }
            self.total_bytes += bytes.len();
            self.spans.push(CachedSpan {
                start,
                data: bytes.to_vec(),
                tick,
            });
        }

        while (self.total_bytes > self.limits.max_bytes || self.spans.len() > self.limits.max_spans)
            && self.spans.len() > 1
        {
            if let Some((evict_idx, _)) = self
                .spans
                .iter()
                .enumerate()
                .min_by_key(|(_, span)| span.tick)
            {
                let removed = self.spans.swap_remove(evict_idx);
                self.total_bytes -= removed.data.len();
            } else {
                break;
            }
        }
    }
}

/// Request-scoped range-caching wrapper around any immutable [`ByteSource`].
pub(crate) struct RangeCacheSource<S> {
    inner: S,
    cache: RefCell<RangeCache>,
}

impl<S> RangeCacheSource<S> {
    /// A cache for one request.
    pub(crate) fn new(inner: S) -> Self {
        Self::with_limits(
            inner,
            RangeCacheLimits {
                max_bytes: RANGE_CACHE_MAX_BYTES,
                max_spans: RANGE_CACHE_MAX_SPANS,
                max_single_span_bytes: RANGE_CACHE_MAX_SINGLE_SPAN_BYTES,
            },
        )
    }

    /// A cache a viewer session keeps across requests.
    pub(crate) fn for_session(inner: S) -> Self {
        Self::with_limits(
            inner,
            RangeCacheLimits {
                max_bytes: SESSION_RANGE_CACHE_MAX_BYTES,
                max_spans: SESSION_RANGE_CACHE_MAX_SPANS,
                max_single_span_bytes: SESSION_RANGE_CACHE_MAX_SINGLE_SPAN_BYTES,
            },
        )
    }

    fn with_limits(inner: S, limits: RangeCacheLimits) -> Self {
        Self {
            inner,
            cache: RefCell::new(RangeCache::new(limits)),
        }
    }

    /// The uncached source.
    pub(crate) fn inner(&self) -> &S {
        &self.inner
    }

    #[cfg(test)]
    pub(crate) fn cached_bytes(&self) -> usize {
        self.cache.borrow().total_bytes
    }

    #[cfg(test)]
    pub(crate) fn cached_spans(&self) -> usize {
        self.cache.borrow().spans.len()
    }
}

impl<S: ByteSource> ByteSource for RangeCacheSource<S> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        if buffer.is_empty() {
            return Ok(());
        }
        let mut gaps = self.cache.borrow_mut().fill_from_cache(offset, buffer);
        if gaps.len() > 1 {
            // Merge gaps across small cached islands, retaining the savings at
            // both ends of the exact range the caller requested.
            let start = gaps[0].0;
            let end = gaps[gaps.len() - 1].1;
            let uncovered: usize = gaps.iter().map(|&(s, e)| e - s).sum();
            if end - start - uncovered < READ_SPLIT_MIN_SAVINGS {
                gaps.clear();
                gaps.push((start, end));
            }
        }
        let cacheable = buffer.len() <= self.cache.borrow().limits.max_single_span_bytes;
        for (start, end) in gaps {
            let slice = &mut buffer[start..end];
            self.inner.read_at(offset + start as u64, slice)?;
            if cacheable {
                self.cache.borrow_mut().insert(offset + start as u64, slice);
            }
        }
        Ok(())
    }

    fn copy_range(&self, offset: u64, len: u64, output: &mut impl Write) -> io::Result<()> {
        if len == 0 {
            return Ok(());
        }
        let max_prefix = usize::try_from(len)
            .unwrap_or(usize::MAX)
            .min(self.cache.borrow().limits.max_bytes);
        if let Some(prefix) = self.cached_prefix(offset, max_prefix) {
            output.write_all(&prefix)?;
            let consumed = prefix.len() as u64;
            if consumed == len {
                return Ok(());
            }
            return self
                .inner
                .copy_range(offset + consumed, len - consumed, output);
        }
        self.inner.copy_range(offset, len, output)
    }

    fn cached_prefix(&self, offset: u64, max_len: usize) -> Option<Vec<u8>> {
        self.cache.borrow_mut().read_cached_prefix(offset, max_len)
    }
}
