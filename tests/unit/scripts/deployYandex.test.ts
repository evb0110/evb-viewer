import { describe, expect, it } from 'vitest';
import { browserWasmCohorts } from '@scripts/stage-browser-wasm.mjs';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import {
    batches,
    createMirrorPublisher,
    isPublishedToMirror,
    mirrorWasmKeys,
    publicVerificationAssets,
    publishBuild,
} from '../../../scripts/deployYandex';

const ENGINE_BINARY = browserWasmPath('evb-engine.wasm').slice(1);
const THREADED_BINARY = browserWasmPath('evb-engine-threads.wasm').slice(1);
const READER_BINARY = browserWasmPath('evb-pdf-reader.wasm').slice(1);
const TILE_BINARY = browserWasmPath('evb-pdf-tile.wasm').slice(1);
const SEARCH_BINARY = browserWasmPath('evb-pdf-search.wasm').slice(1);
const DJVU_BINARY = browserWasmPath('evb-djvu.wasm').slice(1);

describe('Yandex mirror public verification', () => {
    it('checks every browser WebAssembly binary and the hashed bundles before the home page switches', () => {
        const keys = [
            'index.html',
            ENGINE_BINARY,
            READER_BINARY,
            TILE_BINARY,
            SEARCH_BINARY,
            DJVU_BINARY,
            '_nuxt/entry.abc123.js',
            '_nuxt/entry.abc123.css',
            'ocr-models/eng.traineddata',
        ];

        const verified = publicVerificationAssets(keys.map((key) => ({ key }))).map((asset) => asset.key);

        expect(new Set(verified)).toEqual(
            new Set([
                ENGINE_BINARY,
                READER_BINARY,
                TILE_BINARY,
                SEARCH_BINARY,
                DJVU_BINARY,
                '_nuxt/entry.abc123.js',
                '_nuxt/entry.abc123.css',
            ]),
        );
    });

    it('freezes legacy engine paths, omits threaded and PDF.js payloads, and publishes the five mirrored Rust engines', () => {
        const engineKeys = mirrorWasmKeys(process.cwd());
        expect(engineKeys.size).toBe(5);
        expect(isPublishedToMirror(ENGINE_BINARY, engineKeys)).toBe(true);
        expect(isPublishedToMirror(READER_BINARY, engineKeys)).toBe(true);
        expect(isPublishedToMirror(TILE_BINARY, engineKeys)).toBe(true);
        expect(isPublishedToMirror(SEARCH_BINARY, engineKeys)).toBe(true);
        expect(isPublishedToMirror(DJVU_BINARY, engineKeys)).toBe(true);
        expect(isPublishedToMirror(THREADED_BINARY, engineKeys)).toBe(false);
        expect(isPublishedToMirror('wasm/evb-engine.wasm', engineKeys)).toBe(false);
        expect(isPublishedToMirror('wasm/evb-qpdf.wasm', engineKeys)).toBe(false);
        expect(isPublishedToMirror('wasm/evb-pdf-page-ops.wasm', engineKeys)).toBe(false);
        expect(isPublishedToMirror('wasm/evb-tesseract-5.5.3-r3.mjs', engineKeys)).toBe(false);
        expect(isPublishedToMirror('pdf/pdf.worker.min.mjs', engineKeys)).toBe(false);
        expect(isPublishedToMirror('pdfjs/web/viewer.mjs', engineKeys)).toBe(false);
    });

    it('rolls only the changed engine cohort path across the six-asset browser cohort', () => {
        const before = browserWasmCohorts(() => 'a'.repeat(64));
        const after = browserWasmCohorts((source) => (source.endsWith('evb-engine.wasm') ? 'b' : 'a').repeat(64));
        expect(before.map(({ id }) => id).sort()).toEqual([
            'djvu',
            'evb-engine',
            'evb-engine-threads',
            'pdf-reader',
            'pdf-search',
            'pdf-tile',
        ]);
        const original = before.find(({ id }) => id === 'evb-engine')!.members;
        const updated = after.find(({ id }) => id === 'evb-engine')!.members;
        expect(updated).toHaveLength(1);
        expect(updated[0]!.key).not.toBe(original[0]!.key);
        expect(updated[0]!.key).toMatch(/^wasm\/by-content\/[a-f0-9]{64}\/evb-engine\.wasm$/u);
        for (const unchangedId of ['djvu', 'evb-engine-threads', 'pdf-reader', 'pdf-search', 'pdf-tile']) {
            expect(after.find(({ id }) => id === unchangedId)).toEqual(before.find(({ id }) => id === unchangedId));
        }
    });

    it('publishes the home page only after the public host serves the revisioned engine binaries', async () => {
        const events: string[] = [];
        await publishBuild(
            ['index.html', '_nuxt/entry.abc123.js', ENGINE_BINARY, READER_BINARY].map((key) => ({ key })),
            {
                upload: async ({ key }) => {
                    events.push(`upload ${key}`);
                },
                verify: async ({ key }) => {
                    events.push(`verify ${key}`);
                },
                publishIndex: async ({ key }) => {
                    events.push(`publish ${key}`);
                },
            },
        );

        const publishedAt = events.indexOf('publish index.html');
        expect(publishedAt).toBe(events.length - 1);
        for (const key of [ENGINE_BINARY, READER_BINARY]) {
            expect(events.indexOf(`upload ${key}`)).toBeGreaterThanOrEqual(0);
            expect(events.indexOf(`upload ${key}`)).toBeLessThan(events.indexOf(`verify ${key}`));
            expect(events.indexOf(`verify ${key}`)).toBeLessThan(publishedAt);
        }
        expect(events).not.toContain('upload index.html');
    });

    it('keeps the previous home page when the public host does not serve an engine binary', async () => {
        const published: string[] = [];
        await expect(
            publishBuild(
                ['index.html', ENGINE_BINARY, READER_BINARY].map((key) => ({ key })),
                {
                    upload: async () => {},
                    verify: async ({ key }) => {
                        if (key === ENGINE_BINARY) {
                            throw new Error(`Public asset mismatch: ${key}`);
                        }
                    },
                    publishIndex: async ({ key }) => {
                        published.push(key);
                    },
                },
            ),
        ).rejects.toThrow(`Public asset mismatch: ${ENGINE_BINARY}`);
        expect(published).toEqual([]);
    });

    it('reads upload responses to their end, because a cancelled one resets its HTTP/2 stream', async () => {
        const cancelled: string[] = [];
        const read: string[] = [];
        const reply = (status: number, method: string) =>
            new Response(
                new ReadableStream(
                    {
                        pull(controller) {
                            controller.enqueue(new TextEncoder().encode('<reply/>'));
                            controller.close();
                            read.push(method);
                        },
                        cancel() {
                            cancelled.push(method);
                        },
                    },
                    { highWaterMark: 0 },
                ),
                { status },
            );
        const publisher = createMirrorPublisher(
            async (method) => reply(method === 'GET' ? 404 : 200, method),
            'mirror',
            'https://mirror.example',
        );

        await publisher.put({ key: '_nuxt/app.js', body: Buffer.from('app'), sha256: 'a'.repeat(64) });

        expect(cancelled).toEqual([]);
        expect(read).toEqual(['GET', 'PUT']);
    });

    it('runs sliding concurrency without chunk barriers, preserves output order, and stops dispatching after an error', async () => {
        const gates = Array.from({ length: 4 }, () => Promise.withResolvers<number>());
        const started: number[] = [];
        let active = 0;
        let maxActive = 0;

        const run = batches(
            [0, 1, 2, 3],
            async (index) => {
                started.push(index);
                active += 1;
                maxActive = Math.max(maxActive, active);
                try {
                    return await gates[index]!.promise;
                } finally {
                    active -= 1;
                }
            },
            2,
        );

        await Promise.resolve();
        expect(started).toEqual([0, 1]);
        expect(maxActive).toBe(2);

        // Resolving item 1 before item 0 must immediately dispatch item 2 (no chunk barrier).
        gates[1]!.resolve(10);
        await new Promise((resolve) => setImmediate(resolve));
        expect(started).toEqual([0, 1, 2]);

        gates[2]!.resolve(20);
        await new Promise((resolve) => setImmediate(resolve));
        expect(started).toEqual([0, 1, 2, 3]);

        gates[0]!.resolve(0);
        gates[3]!.resolve(30);
        await expect(run).resolves.toEqual([0, 10, 20, 30]);
        expect(maxActive).toBe(2);

        // Errors stop dispatching remaining items and propagate the first rejection.
        const dispatchedAfterError: number[] = [];
        const errGate = Promise.withResolvers<void>();
        const failing = batches(
            [0, 1, 2, 3],
            async (index) => {
                dispatchedAfterError.push(index);
                if (index === 0) {
                    throw new Error('boom-0');
                }
                await errGate.promise;
                return index;
            },
            2,
        );
        await new Promise((resolve) => setImmediate(resolve));
        errGate.resolve();
        await expect(failing).rejects.toThrow('boom-0');
        expect(dispatchedAfterError).toEqual([0, 1]);
    });
});
