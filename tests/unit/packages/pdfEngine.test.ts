import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { PDFDocument, StandardFonts } from 'pdf-lib';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import * as v from 'valibot';
import {
    AnnotationMode,
    PDF_PAGE_TILE_REQUEST_SCHEMA,
    PdfEngineError,
    PdfRangeJspiUnavailableError,
    chooseSubtileGrid,
    compileWasmBinary,
    createPdfEngineWorkerController,
    createPdfPageViewport,
    createSyncPdfReaderRunner,
    isAbortError,
    openDocument,
    openSyncPdfDocument,
    createBytesSyncSource,
    type IPdfDocument,
    type IPdfTextContent,
    type IPdfWorkerLike,
} from '@evb/pdf-engine';
import { openBytes, openFile, openRange } from '@evb/pdf-engine/node';

const REPO_ROOT = resolve(import.meta.dirname, '../../..');
const READER_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-page-ops.wasm');
const TILE_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-tile.wasm');
const TAGGED_FIXTURE_PATH = resolve(REPO_ROOT, 'tests/fixtures/pdf-text/tagged-prose-table.pdf');
const COMPOUND_PAINT_FIXTURE_PATH = resolve(REPO_ROOT, 'tests/fixtures/viewer/compound-paint.pdf');
const ENCRYPTED_FIXTURE_PATH = resolve(REPO_ROOT, 'tests/fixtures/pdf-raster/encrypted.pdf');
const MALFORMED_FIXTURE_PATH = resolve(REPO_ROOT, 'tests/fixtures/public-malformed-viewport.pdf');

function sha256Hex(bytes: ArrayBufferView): string {
    return createHash('sha256')
        .update(new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength))
        .digest('hex');
}

function extractText(content: IPdfTextContent): string {
    return content.items
        .filter((item): item is Extract<(typeof content.items)[number], { str: string }> => 'str' in item)
        .map((item) => item.str)
        .join('');
}

async function createMinimalPdfWithText(label: string, width = 300, height = 200): Promise<Uint8Array> {
    const doc = await PDFDocument.create();
    const font = await doc.embedFont(StandardFonts.Helvetica);
    const page = doc.addPage([width, height]);
    page.drawText(label, { x: 24, y: height - 48, size: 18, font });
    return doc.save({ useObjectStreams: false });
}

function padPdfWithTrailingComment(bytes: Uint8Array, targetLength: number): Uint8Array<ArrayBuffer> {
    if (bytes.byteLength > targetLength) {
        throw new RangeError(`Cannot pad ${bytes.byteLength} bytes to smaller target ${targetLength}`);
    }
    const out = new Uint8Array(targetLength);
    out.set(bytes, 0);
    if (bytes.byteLength === targetLength) {
        return out;
    }
    const delta = targetLength - bytes.byteLength;
    // Append a harmless trailing PDF comment after %%EOF so byte lengths match identically.
    out[bytes.byteLength] = 0x0a; // \n
    if (delta >= 2) {
        out[bytes.byteLength + 1] = 0x25; // %
    }
    for (let index = 2; index < delta; index += 1) {
        out[bytes.byteLength + index] = 0x78; // 'x'
    }
    return out;
}

/** Creates an in-memory `IPdfWorkerLike` wired directly to `createPdfEngineWorkerController`. */
function createInMemoryWorker(): IPdfWorkerLike {
    const messageListeners = new Set<(event: MessageEvent<unknown>) => void>();
    const errorListeners = new Set<(event: ErrorEvent) => void>();
    const messageErrorListeners = new Set<(event: MessageEvent<unknown>) => void>();
    let terminated = false;

    const controller = createPdfEngineWorkerController(
        (reply) => {
            if (terminated) {
                return;
            }
            queueMicrotask(() => {
                if (terminated) {
                    return;
                }
                const event = { data: reply } as MessageEvent<unknown>;
                for (const listener of messageListeners) {
                    listener(event);
                }
            });
        },
        { pageSessionIdleTimeoutMs: 0, highWaterPageSessionIdleTimeoutMs: 0 },
    );

    return {
        postMessage(message: unknown) {
            if (terminated) {
                return;
            }
            void controller.handleMessage(message);
        },
        addEventListener(type, listener) {
            if (type === 'message') {
                messageListeners.add(listener as (event: MessageEvent<unknown>) => void);
            } else if (type === 'error') {
                errorListeners.add(listener as (event: ErrorEvent) => void);
            } else if (type === 'messageerror') {
                messageErrorListeners.add(listener as (event: MessageEvent<unknown>) => void);
            }
        },
        removeEventListener(type, listener) {
            if (type === 'message') {
                messageListeners.delete(listener as (event: MessageEvent<unknown>) => void);
            } else if (type === 'error') {
                errorListeners.delete(listener as (event: ErrorEvent) => void);
            } else if (type === 'messageerror') {
                messageErrorListeners.delete(listener as (event: MessageEvent<unknown>) => void);
            }
        },
        terminate() {
            terminated = true;
            controller.dispose();
            messageListeners.clear();
            errorListeners.clear();
            messageErrorListeners.clear();
        },
    };
}

let readerModule: WebAssembly.Module;
let tileModule: WebAssembly.Module;
let taggedBytes: Uint8Array;
let compoundBytes: Uint8Array;
let encryptedBytes: Uint8Array;
let malformedBytes: Uint8Array;
let sameLengthPdfA: Uint8Array<ArrayBuffer>;
let sameLengthPdfB: Uint8Array<ArrayBuffer>;
let tempDir: string;
let sameLengthPathA: string;
let sameLengthPathB: string;

beforeAll(async () => {
    const [compiledReader, compiledTile, rawPdfA, rawPdfB] = await Promise.all([
        compileWasmBinary(new Uint8Array(readFileSync(READER_WASM_PATH))),
        compileWasmBinary(new Uint8Array(readFileSync(TILE_WASM_PATH))),
        createMinimalPdfWithText('ALPHA-SESSION-A', 300, 200),
        createMinimalPdfWithText('BRAVO-SESSION-B', 420, 260),
    ]);
    readerModule = compiledReader;
    tileModule = compiledTile;

    taggedBytes = new Uint8Array(readFileSync(TAGGED_FIXTURE_PATH));
    compoundBytes = new Uint8Array(readFileSync(COMPOUND_PAINT_FIXTURE_PATH));
    encryptedBytes = new Uint8Array(readFileSync(ENCRYPTED_FIXTURE_PATH));
    malformedBytes = new Uint8Array(readFileSync(MALFORMED_FIXTURE_PATH));

    const targetLength = Math.max(rawPdfA.byteLength, rawPdfB.byteLength) + 16;
    sameLengthPdfA = padPdfWithTrailingComment(rawPdfA, targetLength);
    sameLengthPdfB = padPdfWithTrailingComment(rawPdfB, targetLength);
    expect(sameLengthPdfA.byteLength).toBe(sameLengthPdfB.byteLength);

    tempDir = mkdtempSync(join(tmpdir(), 'evb-pdf-engine-test-'));
    sameLengthPathA = join(tempDir, 'same-length-a.pdf');
    sameLengthPathB = join(tempDir, 'same-length-b.pdf');
    writeFileSync(sameLengthPathA, sameLengthPdfA);
    writeFileSync(sameLengthPathB, sameLengthPdfB);
});

afterAll(() => {
    if (tempDir) {
        rmSync(tempDir, { recursive: true, force: true });
    }
});

describe('@evb/pdf-engine standalone package', () => {
    it('produces identical geometry, text, annotations, structure tree, and RGBA pixel hashes across sync Uint8Array, Node fs positional openFile, and JSPI readRange hosts', async () => {
        const rangeCalls: Array<{ offset: number; length: number }> = [];
        const maxRangeBytes = 4096;

        const docs = await Promise.all([
            openDocument({
                data: taggedBytes,
                readerWasm: readerModule,
                tileWasm: tileModule,
            }),
            openFile(TAGGED_FIXTURE_PATH, {
                readerWasm: readerModule,
                tileWasm: tileModule,
            }),
            openDocument({
                range: {
                    length: taggedBytes.byteLength,
                    maxRangeBytes,
                    async readRange(offset, length, signal) {
                        signal.throwIfAborted();
                        rangeCalls.push({ offset, length });
                        return taggedBytes.slice(offset, offset + length);
                    },
                },
                readerWasm: readerModule,
                tileWasm: tileModule,
            }),
        ]);

        try {
            const snapshots = await Promise.all(
                docs.map(async (doc: IPdfDocument) => {
                    const page = await doc.getPage(1);
                    const viewport = page.getViewport({ scale: 1 });
                    const [textContent, annotations, structTree, rgba] = await Promise.all([
                        page.getTextContent(),
                        page.getAnnotations(),
                        page.getStructTree(),
                        page.renderToRGBA({ viewport }),
                    ]);
                    const streamReader = page.streamTextContent().getReader();
                    const streamedChunks: IPdfTextContent[] = [];
                    for (;;) {
                        const chunk = await streamReader.read();
                        if (chunk.done) {
                            break;
                        }
                        streamedChunks.push(chunk.value);
                    }
                    expect(streamedChunks).toHaveLength(1);
                    expect(extractText(streamedChunks[0]!)).toBe(extractText(textContent));

                    return {
                        numPages: doc.numPages,
                        view: page.view,
                        rotate: page.rotate,
                        userUnit: page.userUnit,
                        viewportWidth: viewport.width,
                        viewportHeight: viewport.height,
                        text: extractText(textContent),
                        annotations,
                        structTree,
                        rgbaWidth: rgba.width,
                        rgbaHeight: rgba.height,
                        rgbaByteLength: rgba.data.byteLength,
                        rgbaHash: sha256Hex(rgba.data),
                    };
                }),
            );

            expect(rangeCalls.length).toBeGreaterThan(0);
            expect(rangeCalls.every((call) => call.length >= 1 && call.length <= maxRangeBytes)).toBe(true);

            const [syncSnap, nodeSnap, jspiSnap] = snapshots;
            expect(syncSnap!.numPages).toBeGreaterThanOrEqual(1);
            expect(syncSnap!.text.length).toBeGreaterThan(0);
            expect(syncSnap!.rgbaByteLength).toBe(syncSnap!.rgbaWidth * syncSnap!.rgbaHeight * 4);
            expect(nodeSnap).toEqual(syncSnap);
            expect(jspiSnap).toEqual(syncSnap);
        } finally {
            await Promise.all(docs.map((doc) => doc.loadingTask.destroy()));
        }
    });

    it('isolates two different same-length PDFs on a shared WASM reader instance and concurrently (RT-02)', async () => {
        const sharedRunner = createSyncPdfReaderRunner(readerModule, tileModule);

        // 1. Sequential reuse on the exact same WASM reader instance.
        const docA = await openSyncPdfDocument(createBytesSyncSource(sameLengthPdfA), {
            readerModule,
            tileModule,
            sharedRunner,
        });
        const pageA = await docA.getPage(1);
        const textA = extractText(await pageA.getTextContent());
        const hashA = sha256Hex((await pageA.renderToRGBA({ viewport: pageA.getViewport({ scale: 1 }) })).data);
        expect(textA).toContain('ALPHA-SESSION-A');
        expect(pageA.view).toEqual([0, 0, 300, 200]);

        const docB = await openSyncPdfDocument(createBytesSyncSource(sameLengthPdfB), {
            readerModule,
            tileModule,
            sharedRunner,
        });
        const pageB = await docB.getPage(1);
        const textB = extractText(await pageB.getTextContent());
        const hashB = sha256Hex((await pageB.renderToRGBA({ viewport: pageB.getViewport({ scale: 1 }) })).data);
        expect(textB).toContain('BRAVO-SESSION-B');
        expect(pageB.view).toEqual([0, 0, 420, 260]);
        expect(hashB).not.toBe(hashA);

        // Interleave back to docA on the same sharedRunner while both remain open.
        const textAAgain = extractText(await pageA.getTextContent());
        expect(textAAgain).toContain('ALPHA-SESSION-A');

        await docA.loadingTask.destroy();
        await docB.loadingTask.destroy();

        // 2. Concurrent Node positional file opens with identical byte length.
        const [fileA, fileB] = await Promise.all([
            openFile(sameLengthPathA, { readerWasm: readerModule, tileWasm: tileModule }),
            openFile(sameLengthPathB, { readerWasm: readerModule, tileWasm: tileModule }),
        ]);
        try {
            const [filePageA, filePageB] = await Promise.all([fileA.getPage(1), fileB.getPage(1)]);
            const [fileTextA, fileTextB] = await Promise.all([filePageA.getTextContent(), filePageB.getTextContent()]);
            expect(extractText(fileTextA)).toContain('ALPHA-SESSION-A');
            expect(extractText(fileTextB)).toContain('BRAVO-SESSION-B');
        } finally {
            await Promise.all([fileA.loadingTask.destroy(), fileB.loadingTask.destroy()]);
        }
    });

    it('returns typed PdfEngineError with code === "encrypted" for encrypted PDFs across all hosts', async () => {
        const attempts = [
            openDocument({ data: encryptedBytes, readerWasm: readerModule, tileWasm: tileModule }),
            openFile(ENCRYPTED_FIXTURE_PATH, { readerWasm: readerModule, tileWasm: tileModule }),
            openRange(
                {
                    length: encryptedBytes.byteLength,
                    async readRange(offset, length) {
                        return encryptedBytes.slice(offset, offset + length);
                    },
                },
                { readerWasm: readerModule, tileWasm: tileModule },
            ),
        ];

        for (const attempt of attempts) {
            let caught: unknown;
            try {
                await attempt;
            } catch (error) {
                caught = error;
            }
            expect(caught).toBeInstanceOf(PdfEngineError);
            expect((caught as PdfEngineError).code).toBe('encrypted');
        }
    });

    it('fails cleanly on malformed PDFs without poisoning subsequent opens on the same runner', async () => {
        const sharedRunner = createSyncPdfReaderRunner(readerModule, tileModule);

        // 1. Page 2 of public-malformed-viewport.pdf has an overflowing MediaBox.
        let malformedViewportError: unknown;
        try {
            const badDoc = await openSyncPdfDocument(createBytesSyncSource(malformedBytes), {
                readerModule,
                tileModule,
                sharedRunner,
            });
            try {
                const badPage = await badDoc.getPage(2);
                await badPage.renderToRGBA({ viewport: badPage.getViewport({ scale: 1 }) });
            } finally {
                await badDoc.loadingTask.destroy();
            }
        } catch (error) {
            malformedViewportError = error;
        }
        expect(malformedViewportError).toBeInstanceOf(PdfEngineError);

        // 2. Truncated/corrupt PDF bytes fail at open with a typed PdfEngineError.
        const corruptBytes = new TextEncoder().encode('%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\n');
        let corruptError: unknown;
        try {
            await openSyncPdfDocument(createBytesSyncSource(corruptBytes), {
                readerModule,
                tileModule,
                sharedRunner,
            });
        } catch (error) {
            corruptError = error;
        }
        expect(corruptError).toBeInstanceOf(PdfEngineError);

        // 3. Subsequent valid document on the exact same runner must open and render cleanly.
        const healthyDoc = await openSyncPdfDocument(createBytesSyncSource(compoundBytes), {
            readerModule,
            tileModule,
            sharedRunner,
        });
        try {
            expect(healthyDoc.numPages).toBeGreaterThanOrEqual(1);
            const page = await healthyDoc.getPage(1);
            const rgba = await page.renderToRGBA({ viewport: page.getViewport({ scale: 1 }) });
            expect(rgba.width).toBeGreaterThan(0);
            expect(rgba.height).toBeGreaterThan(0);
            expect(rgba.data.byteLength).toBe(rgba.width * rgba.height * 4);
        } finally {
            await healthyDoc.loadingTask.destroy();
            sharedRunner.discard();
        }
    });

    it('computes exact viewport geometry, point transforms, rotations, and clone()', () => {
        const viewBox = [10, 20, 210, 320] as const; // 200 x 300 pt
        for (const rotation of [0, 90, 180, 270] as const) {
            const vp = createPdfPageViewport({ viewBox, scale: 2, rotation });
            if (rotation === 0 || rotation === 180) {
                expect(vp.width).toBe(400);
                expect(vp.height).toBe(600);
            } else {
                expect(vp.width).toBe(600);
                expect(vp.height).toBe(400);
            }
            const [vx, vy] = vp.convertToViewportPoint(60, 120);
            const [px, py] = vp.convertToPdfPoint(vx, vy);
            expect(px).toBeCloseTo(60, 6);
            expect(py).toBeCloseTo(120, 6);
        }

        // Negative & >360 rotations normalize cleanly; clone preserves dontFlip unless overridden.
        const neg = createPdfPageViewport({ viewBox, scale: 1, rotation: -90, dontFlip: true });
        expect(neg.width).toBe(300);
        expect(neg.height).toBe(200);
        const cloned = neg.clone({ scale: 1.5 });
        expect(cloned.width).toBe(450);
        expect(cloned.height).toBe(300);
        expect(cloned.dontFlip).toBe(true);
        expect(cloned.clone({ dontFlip: false }).dontFlip).toBe(false);

        expect(() => createPdfPageViewport({ viewBox, scale: 1, rotation: 45 })).toThrow(RangeError);
        expect(() => createPdfPageViewport({ viewBox: [0, 0, 100], scale: 1, rotation: 0 })).toThrow(RangeError);
    });

    it('supports AbortSignal cancellation, rasterTarget, cleanup(), and destroy()', async () => {
        // Pre-aborted open rejects immediately with AbortError.
        const abortedController = new AbortController();
        abortedController.abort();
        await expect(
            openDocument({
                data: sameLengthPdfA,
                readerWasm: readerModule,
                tileWasm: tileModule,
                signal: abortedController.signal,
            }),
        ).rejects.toSatisfy((error: unknown) => isAbortError(error));

        const doc = await openBytes(sameLengthPdfA, { readerWasm: readerModule, tileWasm: tileModule });
        const page = await doc.getPage(1);
        const viewport = page.getViewport({ scale: 1 });

        // render() with headless rasterTarget matches renderToRGBA() pixel-for-pixel.
        const rgba = await page.renderToRGBA({ viewport, annotationMode: AnnotationMode.DISABLE });
        let written: Uint8ClampedArray<ArrayBuffer> | null = null;
        const task = page.render({
            canvas: null,
            viewport,
            annotationMode: AnnotationMode.DISABLE,
            rasterTarget: {
                width: rgba.width,
                height: rgba.height,
                write(pixels) {
                    written = pixels;
                },
            },
        });
        await task.promise;
        expect(written).not.toBeNull();
        expect(sha256Hex(written!)).toBe(sha256Hex(rgba.data));

        // Cancelling a paused render task via onContinue rejects with AbortError.
        const cancelledTask = page.render({
            canvas: null,
            viewport,
            rasterTarget: {
                width: rgba.width,
                height: rgba.height,
                write() {},
            },
        });
        cancelledTask.onContinue = () => {
            cancelledTask.cancel();
        };
        await expect(cancelledTask.promise).rejects.toSatisfy((error: unknown) => isAbortError(error));

        // cleanup() releases caches without destroying the document.
        page.cleanup();
        await doc.cleanup();
        expect(doc.destroyed).toBe(false);
        const reloadedPage = await doc.getPage(1);
        expect(extractText(await reloadedPage.getTextContent())).toContain('ALPHA-SESSION-A');

        // destroy() disposes the document and rejects subsequent operations.
        await doc.loadingTask.destroy();
        expect(doc.destroyed).toBe(true);
        await expect(doc.getPage(1)).rejects.toSatisfy((error: unknown) => isAbortError(error));
    });

    it('throws PdfRangeJspiUnavailableError when JSPI is absent unless allowMaterializeFallback is opted in', async () => {
        const originalSuspending: unknown = Reflect.get(WebAssembly, 'Suspending');
        Reflect.set(WebAssembly, 'Suspending', undefined);
        try {
            await expect(
                openDocument({
                    range: {
                        length: sameLengthPdfA.byteLength,
                        async readRange(offset, length) {
                            return sameLengthPdfA.slice(offset, offset + length);
                        },
                    },
                    readerWasm: readerModule,
                    tileWasm: tileModule,
                }),
            ).rejects.toBeInstanceOf(PdfRangeJspiUnavailableError);

            // Rejects when size exceeds bounded materialization cap.
            await expect(
                openDocument({
                    range: {
                        length: sameLengthPdfA.byteLength,
                        allowMaterializeFallback: true,
                        maxMaterializeBytes: 64,
                        async readRange(offset, length) {
                            return sameLengthPdfA.slice(offset, offset + length);
                        },
                    },
                    readerWasm: readerModule,
                    tileWasm: tileModule,
                }),
            ).rejects.toSatisfy((error: unknown) => error instanceof PdfEngineError && error.code === 'too-large');

            // Succeeds when caller opts into bounded materialization within cap.
            const doc = await openDocument({
                range: {
                    length: sameLengthPdfA.byteLength,
                    maxRangeBytes: 256,
                    allowMaterializeFallback: true,
                    maxMaterializeBytes: sameLengthPdfA.byteLength + 1024,
                    async readRange(offset, length) {
                        return sameLengthPdfA.slice(offset, offset + length);
                    },
                },
                readerWasm: readerModule,
                tileWasm: tileModule,
            });
            try {
                const page = await doc.getPage(1);
                expect(extractText(await page.getTextContent())).toContain('ALPHA-SESSION-A');
            } finally {
                await doc.loadingTask.destroy();
            }
        } finally {
            Reflect.set(WebAssembly, 'Suspending', originalSuspending);
        }
    });

    it('runs Blob, Uint8Array, and JSPI Range tiers through the Worker protocol and preserves typed PdfEngineError', async () => {
        const blob = new Blob([sameLengthPdfA]);
        const [blobDoc, rangeDoc] = await Promise.all([
            openDocument({
                blob,
                readerWasm: readerModule,
                tileWasm: tileModule,
                workerFactory: createInMemoryWorker,
            }),
            openDocument({
                range: {
                    length: sameLengthPdfA.byteLength,
                    maxRangeBytes: 512,
                    async readRange(offset, length) {
                        return sameLengthPdfA.slice(offset, offset + length);
                    },
                },
                readerWasm: readerModule,
                tileWasm: tileModule,
                workerFactory: createInMemoryWorker,
            }),
        ]);

        try {
            const [blobPage, rangePage] = await Promise.all([blobDoc.getPage(1), rangeDoc.getPage(1)]);
            const [blobText, rangeText, blobRgba, rangeRgba] = await Promise.all([
                blobPage.getTextContent(),
                rangePage.getTextContent(),
                blobPage.renderToRGBA({ viewport: blobPage.getViewport({ scale: 1 }) }),
                rangePage.renderToRGBA({ viewport: rangePage.getViewport({ scale: 1 }) }),
            ]);
            expect(extractText(blobText)).toContain('ALPHA-SESSION-A');
            expect(extractText(rangeText)).toBe(extractText(blobText));
            expect(sha256Hex(rangeRgba.data)).toBe(sha256Hex(blobRgba.data));
        } finally {
            await Promise.all([blobDoc.loadingTask.destroy(), rangeDoc.loadingTask.destroy()]);
        }

        // Typed PdfEngineError('encrypted') survives worker boundary.
        await expect(
            openDocument({
                data: encryptedBytes,
                readerWasm: readerModule,
                tileWasm: tileModule,
                workerFactory: createInMemoryWorker,
            }),
        ).rejects.toSatisfy((error: unknown) => error instanceof PdfEngineError && error.code === 'encrypted');
    });

    it('validates tile requests via Valibot and computes bounded subtile grids', () => {
        const grid = chooseSubtileGrid(4096, 4096);
        expect(grid.total).toBeGreaterThan(1);
        expect(grid.innerWidth).toBeGreaterThan(0);
        expect(grid.innerHeight).toBeGreaterThan(0);

        const singular = v.safeParse(PDF_PAGE_TILE_REQUEST_SCHEMA, {
            pageNumber: 1,
            width: 100,
            height: 100,
            matrix: [0, 0, 0, 0, 0, 0],
            opaque: true,
            intent: 'display',
        });
        expect(singular.success).toBe(false);

        const oversized = v.safeParse(PDF_PAGE_TILE_REQUEST_SCHEMA, {
            pageNumber: 1,
            width: 8192,
            height: 8192,
            matrix: [1, 0, 0, 1, 0, 0],
            opaque: true,
            intent: 'display',
        });
        expect(oversized.success).toBe(false);
    });
});
