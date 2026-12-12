import { describe, expect, it } from 'vitest';
import { createAsyncRangeBlockReader } from '@app/platform/browser-api/rangePdfBlockCache';

function makePatternBytes(length: number): Uint8Array {
    const bytes = new Uint8Array(length);
    for (let i = 0; i < length; i += 1) {
        bytes[i] = (i * 31 + 17) & 0xff;
    }
    return bytes;
}

describe('createAsyncRangeBlockReader', () => {
    it('preserves tail offsets above 4 GiB and copies only the requested view over a block boundary', async () => {
        const base = 2 ** 32;
        const requests: number[] = [];
        const reader = createAsyncRangeBlockReader({
            totalLength: base + 10,
            maxRangeBytes: 1024,
            async fetchRange(offset, length) {
                requests.push(offset);
                const allocation = new Uint8Array(length + 20).fill(99);
                const view = allocation.subarray(7, 7 + length);
                view.fill(offset === base ? 2 : 1);
                return view;
            },
        });
        const bytes = new Uint8Array(12);
        await reader.readInto(bytes, base - 2);
        expect(requests).toEqual([base - 1024, base]);
        expect(Array.from(bytes)).toEqual([1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]);
    });

    it('serves overlapping small reads from the bounded LRU block cache without duplicate fetches', async () => {
        const source = makePatternBytes(200_000);
        const requests: Array<{ offset: number; length: number }> = [];
        let active = 0;
        let maxConcurrent = 0;

        const reader = createAsyncRangeBlockReader({
            totalLength: source.byteLength,
            maxRangeBytes: 32_768,
            blockBytes: 16_384,
            maxCacheBytes: 65_536,
            async fetchRange(offset, length) {
                active += 1;
                maxConcurrent = Math.max(maxConcurrent, active);
                requests.push({ offset, length });
                await Promise.resolve();
                active -= 1;
                return source.slice(offset, offset + length);
            },
        });

        const first = new Uint8Array(4096);
        await reader.readInto(first, 1000);
        expect(first).toEqual(source.subarray(1000, 5096));

        const overlapping = new Uint8Array(4096);
        await reader.readInto(overlapping, 3000);
        expect(overlapping).toEqual(source.subarray(3000, 7096));

        const crossBlock = new Uint8Array(4096);
        await reader.readInto(crossBlock, 15_000);
        expect(crossBlock).toEqual(source.subarray(15_000, 19_096));

        expect(maxConcurrent).toBe(1);
        expect(requests).toEqual([
            { offset: 0, length: 16_384 },
            { offset: 16_384, length: 16_384 },
        ]);
        expect(reader.stats().cacheHits).toBeGreaterThanOrEqual(2);
        expect(reader.stats().cacheMisses).toBe(2);
        expect(reader.stats().cachedBlocks).toBe(2);
    });

    it('evicts least-recently-used blocks when cache budget is reached and respects maxRangeBytes', async () => {
        const source = makePatternBytes(20_000);
        const requests: Array<{ offset: number; length: number }> = [];

        const reader = createAsyncRangeBlockReader({
            totalLength: source.byteLength,
            maxRangeBytes: 2048,
            blockBytes: 4096, // clamped to maxRangeBytes (2048)
            maxCacheBytes: 4096, // holds at most 2 blocks of 2048
            async fetchRange(offset, length) {
                expect(length).toBeLessThanOrEqual(2048);
                requests.push({ offset, length });
                return source.slice(offset, offset + length);
            },
        });

        expect(reader.stats().blockBytes).toBe(2048);
        expect(reader.stats().maxCachedBlocks).toBe(2);

        const buf = new Uint8Array(16);
        await reader.readInto(buf, 0); // miss block 0 -> cache [0]
        await reader.readInto(buf, 2048); // miss block 1 -> cache [0, 1]
        await reader.readInto(buf, 10); // hit block 0 -> cache [1, 0]
        await reader.readInto(buf, 4096); // miss block 2 -> evicts block 1, cache [0, 2]
        await reader.readInto(buf, 20); // hit block 0
        await reader.readInto(buf, 2060); // miss block 1 (was evicted)

        expect(requests).toEqual([
            { offset: 0, length: 2048 },
            { offset: 2048, length: 2048 },
            { offset: 4096, length: 2048 },
            { offset: 2048, length: 2048 },
        ]);
        expect(reader.stats().cachedBlocks).toBe(2);
    });

    it('streams large reads directly in sequential maxRangeBytes chunks without thrashing cached blocks', async () => {
        const source = makePatternBytes(100_000);
        const requests: Array<{ offset: number; length: number }> = [];
        let active = 0;
        let maxConcurrent = 0;

        const reader = createAsyncRangeBlockReader({
            totalLength: source.byteLength,
            maxRangeBytes: 8192,
            blockBytes: 4096,
            maxCacheBytes: 16_384,
            uncachedReadThresholdBytes: 10_000,
            async fetchRange(offset, length) {
                active += 1;
                maxConcurrent = Math.max(maxConcurrent, active);
                requests.push({ offset, length });
                await Promise.resolve();
                active -= 1;
                return source.slice(offset, offset + length);
            },
        });

        // Prime block 0 in cache.
        const head = new Uint8Array(64);
        await reader.readInto(head, 0);
        expect(requests).toHaveLength(1);

        // Large direct read > 10_000 bytes must stream in <= 8192 byte chunks sequentially.
        const large = new Uint8Array(20_000);
        await reader.readInto(large, 12_000);
        expect(large).toEqual(source.subarray(12_000, 32_000));
        expect(maxConcurrent).toBe(1);
        expect(requests.slice(1)).toEqual([
            { offset: 12_000, length: 8192 },
            { offset: 20_192, length: 8192 },
            { offset: 28_384, length: 3616 },
        ]);

        // Block 0 must still be cached after the large direct read.
        const headAgain = new Uint8Array(64);
        await reader.readInto(headAgain, 0);
        expect(headAgain).toEqual(source.subarray(0, 64));
        expect(requests).toHaveLength(4);
        expect(reader.stats().directReads).toBe(1);
    });

    it('rejects out-of-bounds reads, short range replies, and re-entrant concurrent fetches, and clears cache on clear()', async () => {
        const source = makePatternBytes(1024);
        let calls = 0;
        let shortReply = false;

        const reader = createAsyncRangeBlockReader({
            totalLength: source.byteLength,
            maxRangeBytes: 512,
            blockBytes: 512,
            maxCacheBytes: 1024,
            async fetchRange(offset, length) {
                calls += 1;
                if (shortReply) {
                    return source.slice(offset, offset + Math.max(0, length - 1));
                }
                return source.slice(offset, offset + length);
            },
        });

        await expect(reader.readInto(new Uint8Array(10), 1020)).rejects.toThrow('cross-reference');
        await expect(reader.readInto(new Uint8Array(10), -1)).rejects.toThrow('cross-reference');

        const buf = new Uint8Array(16);
        await reader.readInto(buf, 0);
        expect(calls).toBe(1);
        await reader.readInto(buf, 0);
        expect(calls).toBe(1);

        reader.clear();
        await reader.readInto(buf, 0);
        expect(calls).toBe(2);

        reader.clear();
        shortReply = true;
        await expect(reader.readInto(buf, 0)).rejects.toThrow('cross-reference');
    });
});
