//! Bounded LRU byte-range cache for `ByteSource`.
//!
//! Coalesces overlapping and repeated range reads (such as `startxref` tail
//! reads followed by `xref`, object-header windows, `endstream` probes, and
//! small streams) without speculative read-ahead past the caller's requested
//! interval, preserving all sparse-loading non-overlap guarantees.

use std::cell::RefCell;
use std::io::{self, Write};

use super::ByteSource;

/// Maximum total bytes retained across all cached spans (default one-shot budget).
pub(crate) const RANGE_CACHE_MAX_BYTES: usize = 256 * 1024;
/// Maximum number of cached spans retained at once (default one-shot budget).
pub(crate) const RANGE_CACHE_MAX_SPANS: usize = 64;
/// Largest single span admitted into the cache (matches `TAIL_BYTES` = 64 KiB
/// so the terminal xref window is cached while multi-hundred-KiB image streams
/// do not evict metadata).
pub(crate) const RANGE_CACHE_MAX_SINGLE_SPAN_BYTES: usize = 64 * 1024;
/// Session-scoped range-cache limits (2 MiB, zero speculative read-ahead).
pub(crate) const SESSION_RANGE_CACHE_MAX_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const SESSION_RANGE_CACHE_MAX_SPANS: usize = 256;
pub(crate) const SESSION_RANGE_CACHE_MAX_SINGLE_SPAN_BYTES: usize = 128 * 1024;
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

struct RangeCache {
    /// Spans kept sorted by `start` ascending for O(log S) lookup and
    /// low-churn adjacent appending without speculative read-ahead.
    spans: Vec<CachedSpan>,
    total_bytes: usize,
    tick: u64,
    max_bytes: usize,
    max_spans: usize,
    max_single_span_bytes: usize,
}

impl Default for RangeCache {
    fn default() -> Self {
        Self::with_limits(
            RANGE_CACHE_MAX_BYTES,
            RANGE_CACHE_MAX_SPANS,
            RANGE_CACHE_MAX_SINGLE_SPAN_BYTES,
        )
    }
}

impl RangeCache {
    fn with_limits(max_bytes: usize, max_spans: usize, max_single_span_bytes: usize) -> Self {
        Self {
            spans: Vec::new(),
            total_bytes: 0,
            tick: 0,
            max_bytes,
            max_spans,
            max_single_span_bytes,
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    /// Finds the index of the span covering `cursor` that reaches the farthest.
    fn best_span_covering(&self, cursor: u64) -> Option<usize> {
        let upper = self.spans.partition_point(|span| span.start <= cursor);
        let mut best: Option<(usize, u64)> = None;
        for (idx, span) in self.spans[..upper].iter().enumerate() {
            let end = span.end();
            if end > cursor && best.is_none_or(|(_, best_end)| end > best_end) {
                best = Some((idx, end));
            }
        }
        best.map(|(idx, _)| idx)
    }

    fn with_cached_prefix<R>(
        &mut self,
        offset: u64,
        max_len: usize,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Option<R> {
        if max_len == 0 || self.spans.is_empty() {
            return None;
        }
        let first_idx = self.best_span_covering(offset)?;
        let tick = self.next_tick();
        self.spans[first_idx].tick = tick;
        let rel = (offset - self.spans[first_idx].start) as usize;
        let first_take = (self.spans[first_idx].data.len() - rel).min(max_len);
        let next_cursor = offset.saturating_add(first_take as u64);

        // Zero-copy fast path: single span covers `max_len` or no adjacent span continues.
        if first_take == max_len || self.best_span_covering(next_cursor).is_none() {
            let slice = &self.spans[first_idx].data[rel..rel + first_take];
            return Some(f(slice));
        }

        // Multi-span fallback: stitch adjacent cached spans into a temporary buffer.
        let mut out = Vec::with_capacity(first_take.saturating_mul(2).min(max_len));
        out.extend_from_slice(&self.spans[first_idx].data[rel..rel + first_take]);
        let mut cursor = next_cursor;
        while out.len() < max_len {
            let Some(idx) = self.best_span_covering(cursor) else {
                break;
            };
            self.spans[idx].tick = tick;
            let span = &self.spans[idx];
            let s_rel = (cursor - span.start) as usize;
            let take = (span.data.len() - s_rel).min(max_len - out.len());
            out.extend_from_slice(&span.data[s_rel..s_rel + take]);
            cursor = cursor.saturating_add(take as u64);
        }
        Some(f(&out))
    }

    fn read_cached_prefix(&mut self, offset: u64, max_len: usize) -> Option<Vec<u8>> {
        self.with_cached_prefix(offset, max_len, |slice| slice.to_vec())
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

        let upper = self.spans.partition_point(|span| span.start < req_end);
        let tick = self.next_tick();
        let mut covered: Vec<(usize, usize)> = Vec::new();
        for span in &mut self.spans[..upper] {
            let s_end = span.end();
            if s_end <= offset {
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
        if bytes.is_empty() || bytes.len() > self.max_single_span_bytes {
            return;
        }
        let Some(end) = start.checked_add(bytes.len() as u64) else {
            return;
        };
        let tick = self.next_tick();

        // Check whether an existing span already covers `[start, end)` and collect
        // overlapping/adjacent span indices (only spans with `span.start <= end`).
        let upper = self.spans.partition_point(|span| span.start <= end);
        let mut merged_start = start;
        let mut merged_end = end;
        let mut overlapping_indices = Vec::new();
        for (idx, span) in self.spans[..upper].iter_mut().enumerate() {
            let s_end = span.end();
            if span.start <= start && s_end >= end {
                span.tick = tick;
                return;
            }
            if s_end >= start {
                overlapping_indices.push(idx);
                merged_start = merged_start.min(span.start);
                merged_end = merged_end.max(s_end);
            }
        }

        let merged_len =
            usize::try_from(merged_end.saturating_sub(merged_start)).unwrap_or(usize::MAX);
        if overlapping_indices.len() == 1
            && merged_len <= self.max_single_span_bytes
            && self.spans[overlapping_indices[0]].start <= start
        {
            // Fast path: extend the single preceding/overlapping span in place
            // without reallocating and copying its existing prefix every time.
            let idx = overlapping_indices[0];
            let span = &mut self.spans[idx];
            let old_end = span.end();
            let append_from = (old_end - start) as usize;
            if append_from < bytes.len() {
                let tail = &bytes[append_from..];
                span.data.extend_from_slice(tail);
                self.total_bytes += tail.len();
            }
            span.tick = tick;
        } else if !overlapping_indices.is_empty() && merged_len <= self.max_single_span_bytes {
            let mut combined = vec![0u8; merged_len];
            for &idx in &overlapping_indices {
                let span = &self.spans[idx];
                let dst = (span.start - merged_start) as usize;
                combined[dst..dst + span.data.len()].copy_from_slice(&span.data);
            }
            let new_dst = (start - merged_start) as usize;
            combined[new_dst..new_dst + bytes.len()].copy_from_slice(bytes);

            for &idx in overlapping_indices.iter().rev() {
                let removed = self.spans.remove(idx);
                self.total_bytes -= removed.data.len();
            }
            self.total_bytes += combined.len();
            let pos = self.spans.partition_point(|span| span.start < merged_start);
            self.spans.insert(
                pos,
                CachedSpan {
                    start: merged_start,
                    data: combined,
                    tick,
                },
            );
        } else {
            if !overlapping_indices.is_empty() {
                // Remove spans strictly covered by the new span so we don't
                // retain redundant duplicates when a merge exceeds the single-span cap.
                for &idx in overlapping_indices.iter().rev() {
                    if self.spans[idx].start >= start && self.spans[idx].end() <= end {
                        let removed = self.spans.remove(idx);
                        self.total_bytes -= removed.data.len();
                    }
                }
            }
            self.total_bytes += bytes.len();
            let pos = self.spans.partition_point(|span| span.start < start);
            self.spans.insert(
                pos,
                CachedSpan {
                    start,
                    data: bytes.to_vec(),
                    tick,
                },
            );
        }

        while (self.total_bytes > self.max_bytes || self.spans.len() > self.max_spans)
            && self.spans.len() > 1
        {
            if let Some((evict_idx, _)) = self
                .spans
                .iter()
                .enumerate()
                .min_by_key(|(_, span)| span.tick)
            {
                let removed = self.spans.remove(evict_idx);
                self.total_bytes -= removed.data.len();
            } else {
                break;
            }
        }
    }
}

/// Request-scoped or session-scoped range-caching wrapper around any immutable [`ByteSource`].
pub(crate) struct RangeCacheSource<S> {
    inner: S,
    cache: RefCell<RangeCache>,
}

impl<S> RangeCacheSource<S> {
    pub(crate) fn new(inner: S) -> Self {
        Self {
            inner,
            cache: RefCell::new(RangeCache::default()),
        }
    }

    pub(crate) fn for_session(inner: S) -> Self {
        Self {
            inner,
            cache: RefCell::new(RangeCache::with_limits(
                SESSION_RANGE_CACHE_MAX_BYTES,
                SESSION_RANGE_CACHE_MAX_SPANS,
                SESSION_RANGE_CACHE_MAX_SINGLE_SPAN_BYTES,
            )),
        }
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
        let cacheable = buffer.len() <= self.cache.borrow().max_single_span_bytes;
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
        let max_bytes = self.cache.borrow().max_bytes;
        let max_prefix = usize::try_from(len).unwrap_or(usize::MAX).min(max_bytes);
        if let Some(write_res) = self.with_cached_prefix(offset, max_prefix, |prefix| {
            output.write_all(prefix).map(|()| prefix.len() as u64)
        }) {
            let consumed = write_res?;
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

    fn with_cached_prefix<R>(
        &self,
        offset: u64,
        max_len: usize,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Option<R> {
        self.cache
            .borrow_mut()
            .with_cached_prefix(offset, max_len, f)
    }
}
