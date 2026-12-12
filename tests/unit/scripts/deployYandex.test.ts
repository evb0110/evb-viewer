import { describe, expect, it } from 'vitest';
import { browserWasmCohorts } from '@scripts/stage-browser-wasm.mjs';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { batches, isPublishedToMirror, mirrorWasmKeys, publicVerificationAssets, publishBuild } from '../../../scripts/deployYandex';

const ENGINE_MODULE = browserWasmPath('evb-tesseract.mjs').slice(1);
const ENGINE_BINARY = browserWasmPath('evb-tesseract.wasm').slice(1);

describe('Yandex mirror public verification', () => {
    it('checks each engine factory module with its WebAssembly binary and the hashed bundles before the home page switches', () => {
        const tileBinary = browserWasmPath('evb-pdf-tile.wasm').slice(1);
        const pageOpsBinary = browserWasmPath('evb-pdf-page-ops.wasm').slice(1);
        const keys = [
            'index.html',
            ENGINE_MODULE,
            ENGINE_BINARY,
            tileBinary,
            pageOpsBinary,
            browserWasmPath('evb-djvulibre.mjs').slice(1),
            browserWasmPath('evb-djvulibre.wasm').slice(1),
            '_nuxt/entry.abc123.js',
            '_nuxt/entry.abc123.css',
            'ocr-models/eng.traineddata',
        ];

        const verified = publicVerificationAssets(keys.map((key) => ({ key }))).map((asset) => asset.key);

        expect(new Set(verified)).toEqual(
            new Set([
                ENGINE_MODULE,
                ENGINE_BINARY,
                tileBinary,
                pageOpsBinary,
                browserWasmPath('evb-djvulibre.mjs').slice(1),
                browserWasmPath('evb-djvulibre.wasm').slice(1),
                '_nuxt/entry.abc123.js',
                '_nuxt/entry.abc123.css',
            ]),
        );
    });

    it('freezes legacy engine paths, omits threaded and PDF.js payloads, and publishes Rust PDF engines', () => {
        const engineKeys = mirrorWasmKeys(process.cwd());
        expect(isPublishedToMirror(browserWasmPath('evb-pdf-tile.wasm').slice(1), engineKeys)).toBe(true);
        expect(isPublishedToMirror(browserWasmPath('evb-pdf-page-ops.wasm').slice(1), engineKeys)).toBe(true);
        expect(isPublishedToMirror(browserWasmPath('evb-pdf-image-combine-host.wasm').slice(1), engineKeys)).toBe(true);
        expect(isPublishedToMirror(browserWasmPath('evb-scan-cleanup-threads.wasm').slice(1), engineKeys)).toBe(false);
        expect(isPublishedToMirror('wasm/evb-qpdf.wasm', engineKeys)).toBe(false);
        expect(isPublishedToMirror('wasm/evb-tesseract-5.5.3-r3.mjs', engineKeys)).toBe(false);
        expect(isPublishedToMirror('pdf/pdf.worker.min.mjs', engineKeys)).toBe(false);
        expect(isPublishedToMirror('pdfjs/web/viewer.mjs', engineKeys)).toBe(false);
        expect(isPublishedToMirror(ENGINE_MODULE, engineKeys)).toBe(true);
        expect(isPublishedToMirror(ENGINE_BINARY, engineKeys)).toBe(true);
    });

    it('changes both qpdf paths when only its glue changes', () => {
        const before = browserWasmCohorts(() => 'a'.repeat(64));
        const after = browserWasmCohorts((source) => (source.endsWith('evb-qpdf.mjs') ? 'b' : 'a').repeat(64));
        const original = before.find(({ id }) => id === 'qpdf')!.members;
        const updated = after.find(({ id }) => id === 'qpdf')!.members;
        for (const [index, member] of updated.entries()) {
            expect(member.key).not.toBe(original[index]!.key);
        }
        expect(new Set(updated.map(({ key }) => key.slice(0, key.lastIndexOf('/')))).size).toBe(1);
        expect(after.find(({ id }) => id === 'tesseract')).toEqual(before.find(({ id }) => id === 'tesseract'));
    });

    it('publishes the home page only after the public host serves the revisioned engine pair', async () => {
        const events: string[] = [];
        await publishBuild(
            ['index.html', '_nuxt/entry.abc123.js', ENGINE_MODULE, ENGINE_BINARY].map((key) => ({ key })),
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
        for (const key of [ENGINE_MODULE, ENGINE_BINARY]) {
            expect(events.indexOf(`upload ${key}`)).toBeGreaterThanOrEqual(0);
            expect(events.indexOf(`upload ${key}`)).toBeLessThan(events.indexOf(`verify ${key}`));
            expect(events.indexOf(`verify ${key}`)).toBeLessThan(publishedAt);
        }
        expect(events).not.toContain('upload index.html');
    });

    it('keeps the previous home page when the public host does not serve the engine module', async () => {
        const published: string[] = [];
        await expect(
            publishBuild(
                ['index.html', ENGINE_MODULE, ENGINE_BINARY].map((key) => ({ key })),
                {
                    upload: async () => {},
                    verify: async ({ key }) => {
                        if (key === ENGINE_MODULE) {
                            throw new Error(`Public asset mismatch: ${key}`);
                        }
                    },
                    publishIndex: async ({ key }) => {
                        published.push(key);
                    },
                },
            ),
        ).rejects.toThrow(`Public asset mismatch: ${ENGINE_MODULE}`);
        expect(published).toEqual([]);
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
