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
    PDF_VIEWER_OUTLINE_ITEMS_SCHEMA,
    PdfEngineError,
    PdfRangeJspiUnavailableError,
    chooseSubtileGrid,
    compileWasmBinary,
    createBytesSyncSource,
    createPdfEngineWorkerController,
    createPdfPageViewport,
    createSyncPdfReaderRunner,
    isAbortError,
    openDocument,
    openSyncPdfDocument,
    type IPdfDocument,
    type IPdfTextContent,
    type IPdfWorkerLike,
} from '@evb/pdf-engine';
import { openBytes, openFile, openRange } from '@evb/pdf-engine/node';

const REPO_ROOT = resolve(import.meta.dirname, '../../..');
const READER_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-reader.wasm');
const LEGACY_PAGE_OPS_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-page-ops.wasm');
const TILE_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-tile.wasm');
const TAGGED_FIXTURE_PATH = resolve(REPO_ROOT, 'tests/fixtures/pdf-text/tagged-prose-table.pdf');
const COMPOUND_PAINT_FIXTURE_PATH = resolve(REPO_ROOT, 'tests/fixtures/viewer/compound-paint.pdf');
const ENCRYPTED_FIXTURE_PATH = resolve(REPO_ROOT, 'tests/fixtures/pdf-raster/encrypted.pdf');
const PASSWORD_FIXTURE_B64_PATH = resolve(REPO_ROOT, 'tests/fixtures/electron/password-protected.pdf.b64');
const PASSWORD_FIXTURE_SECRET = 'frame-secret';
const OUTLINE_SMOKE_FIXTURE_PATH = resolve(REPO_ROOT, 'tests/fixtures/release/packaged-core-smoke.pdf');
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

function hasNonWhitePixel(rgba: Uint8ClampedArray): boolean {
    for (let index = 0; index < rgba.byteLength; index += 4) {
        if (rgba[index] !== 255 || rgba[index + 1] !== 255 || rgba[index + 2] !== 255) {
            return true;
        }
    }
    return false;
}

async function createMinimalPdfWithText(label: string, width = 300, height = 200): Promise<Uint8Array> {
    const doc = await PDFDocument.create();
    const font = await doc.embedFont(StandardFonts.Helvetica);
    const page = doc.addPage([width, height]);
    page.drawText(label, { x: 24, y: height - 48, size: 18, font });
    return doc.save({ useObjectStreams: false });
}

async function createPdfWithMetadata(): Promise<Uint8Array> {
    const doc = await PDFDocument.create();
    doc.setTitle('EVB Engine Metadata Spec');
    doc.setAuthor('EVB Authors');
    doc.setSubject('Standalone PDF Engine');
    doc.setKeywords(['pdf', 'wasm', 'hayro']);
    doc.setCreator('EVB Unit Test');
    doc.setProducer('pdf-lib');
    const font = await doc.embedFont(StandardFonts.Helvetica);
    const page = doc.addPage([300, 200]);
    page.drawText('Metadata Test Page', { x: 24, y: 150, size: 16, font });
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
let legacyPageOpsModule: WebAssembly.Module;
let tileModule: WebAssembly.Module;
let taggedBytes: Uint8Array;
let compoundBytes: Uint8Array;
let encryptedBytes: Uint8Array;
let passwordProtectedBytes: Uint8Array<ArrayBuffer>;
let outlineSmokeBytes: Uint8Array;
let metadataPdfBytes: Uint8Array;
let malformedBytes: Uint8Array;
let sameLengthPdfA: Uint8Array<ArrayBuffer>;
let sameLengthPdfB: Uint8Array<ArrayBuffer>;
let tempDir: string;
let sameLengthPathA: string;
let sameLengthPathB: string;
let passwordProtectedPath: string;

beforeAll(async () => {
    const [compiledReader, compiledLegacy, compiledTile, rawPdfA, rawPdfB, builtMetadataPdf] = await Promise.all([
        compileWasmBinary(new Uint8Array(readFileSync(READER_WASM_PATH))),
        compileWasmBinary(new Uint8Array(readFileSync(LEGACY_PAGE_OPS_WASM_PATH))),
        compileWasmBinary(new Uint8Array(readFileSync(TILE_WASM_PATH))),
        createMinimalPdfWithText('ALPHA-SESSION-A', 300, 200),
        createMinimalPdfWithText('BRAVO-SESSION-B', 420, 260),
        createPdfWithMetadata(),
    ]);
    readerModule = compiledReader;
    legacyPageOpsModule = compiledLegacy;
    tileModule = compiledTile;

    taggedBytes = new Uint8Array(readFileSync(TAGGED_FIXTURE_PATH));
    compoundBytes = new Uint8Array(readFileSync(COMPOUND_PAINT_FIXTURE_PATH));
    encryptedBytes = new Uint8Array(readFileSync(ENCRYPTED_FIXTURE_PATH));
    passwordProtectedBytes = new Uint8Array(Buffer.from(readFileSync(PASSWORD_FIXTURE_B64_PATH, 'utf8').trim(), 'base64')).slice();
    outlineSmokeBytes = new Uint8Array(readFileSync(OUTLINE_SMOKE_FIXTURE_PATH));
    metadataPdfBytes = builtMetadataPdf;
    malformedBytes = new Uint8Array(readFileSync(MALFORMED_FIXTURE_PATH));

    const targetLength = Math.max(rawPdfA.byteLength, rawPdfB.byteLength) + 16;
    sameLengthPdfA = padPdfWithTrailingComment(rawPdfA, targetLength);
    sameLengthPdfB = padPdfWithTrailingComment(rawPdfB, targetLength);
    expect(sameLengthPdfA.byteLength).toBe(sameLengthPdfB.byteLength);

    tempDir = mkdtempSync(join(tmpdir(), 'evb-pdf-engine-test-'));
    sameLengthPathA = join(tempDir, 'same-length-a.pdf');
    sameLengthPathB = join(tempDir, 'same-length-b.pdf');
    passwordProtectedPath = join(tempDir, 'password-protected.pdf');
    writeFileSync(sameLengthPathA, sameLengthPdfA);
    writeFileSync(sameLengthPathB, sameLengthPdfB);
    writeFileSync(passwordProtectedPath, passwordProtectedBytes);
});

afterAll(() => {
    if (tempDir) {
        rmSync(tempDir, { recursive: true, force: true });
    }
});

describe('@evb/pdf-engine standalone package (evb-pdf-reader.wasm + evb-pdf-tile.wasm)', () => {
    it('produces identical geometry, text, annotations, structure tree, metadata, outline, and RGBA pixel hashes across sync Uint8Array, Node fs positional openFile, and JSPI readRange hosts', async () => {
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
                    const [metadata, outline, page] = await Promise.all([doc.getMetadata(), doc.getOutline(), doc.getPage(1)]);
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
                        metadata,
                        outline,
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
            expect(syncSnap!.metadata.isEncrypted).toBe(false);
            expect(syncSnap!.metadata.pdfVersion.length).toBeGreaterThan(0);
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

    it('auto-decrypts owner-locked empty-password PDFs on evb-pdf-reader.wasm across sync, Node openFile, JSPI openRange, and Worker', async () => {
        const docs = await Promise.all([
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
            openDocument({
                data: encryptedBytes,
                readerWasm: readerModule,
                tileWasm: tileModule,
                workerFactory: createInMemoryWorker,
            }),
        ]);

        try {
            const snapshots = await Promise.all(
                docs.map(async (doc) => {
                    const [metadata, page] = await Promise.all([doc.getMetadata(), doc.getPage(1)]);
                    const rgba = await page.renderToRGBA({ viewport: page.getViewport({ scale: 1 }) });
                    return {
                        numPages: doc.numPages,
                        isEncrypted: metadata.isEncrypted,
                        width: rgba.width,
                        height: rgba.height,
                        nonWhite: hasNonWhitePixel(rgba.data),
                        hash: sha256Hex(rgba.data),
                    };
                }),
            );
            const [syncSnap, fileSnap, rangeSnap, workerSnap] = snapshots;
            expect(syncSnap!.numPages).toBeGreaterThanOrEqual(1);
            expect(syncSnap!.isEncrypted).toBe(true);
            expect(syncSnap!.width).toBeGreaterThan(0);
            expect(syncSnap!.height).toBeGreaterThan(0);
            expect(syncSnap!.nonWhite).toBe(true);
            expect(fileSnap).toEqual(syncSnap);
            expect(rangeSnap).toEqual(syncSnap);
            expect(workerSnap).toEqual(syncSnap);
        } finally {
            await Promise.all(docs.map((doc) => doc.loadingTask.destroy()));
        }
    });

    it('rejects missing or wrong user password with needs-password and unlocks with the right password across sync, Node openFile, JSPI openRange, and Worker', async () => {
        const makeRange = () => ({
            length: passwordProtectedBytes.byteLength,
            maxRangeBytes: 1024,
            async readRange(offset: number, length: number) {
                return passwordProtectedBytes.slice(offset, offset + length);
            },
        });

        // 1. Missing and wrong passwords fail with typed PdfEngineError('needs-password').
        for (const badPassword of [undefined, 'wrong-password']) {
            const attempts = [
                openDocument({
                    data: passwordProtectedBytes,
                    readerWasm: readerModule,
                    tileWasm: tileModule,
                    password: badPassword,
                }),
                openFile(passwordProtectedPath, {
                    readerWasm: readerModule,
                    tileWasm: tileModule,
                    password: badPassword,
                }),
                openRange(makeRange(), {
                    readerWasm: readerModule,
                    tileWasm: tileModule,
                    password: badPassword,
                }),
                openDocument({
                    data: passwordProtectedBytes,
                    readerWasm: readerModule,
                    tileWasm: tileModule,
                    password: badPassword,
                    workerFactory: createInMemoryWorker,
                }),
            ];

            for (const attempt of attempts) {
                await expect(attempt).rejects.toSatisfy(
                    (error: unknown) => error instanceof PdfEngineError && error.code === 'needs-password',
                );
            }
        }

        // 2. Correct password unlocks, extracts text, renders identical RGBA pixels, and survives cleanup().
        const docs = await Promise.all([
            openDocument({
                data: passwordProtectedBytes,
                readerWasm: readerModule,
                tileWasm: tileModule,
                password: PASSWORD_FIXTURE_SECRET,
            }),
            openFile(passwordProtectedPath, {
                readerWasm: readerModule,
                tileWasm: tileModule,
                password: PASSWORD_FIXTURE_SECRET,
            }),
            openRange(makeRange(), {
                readerWasm: readerModule,
                tileWasm: tileModule,
                password: PASSWORD_FIXTURE_SECRET,
            }),
            openDocument({
                blob: new Blob([passwordProtectedBytes]),
                readerWasm: readerModule,
                tileWasm: tileModule,
                password: PASSWORD_FIXTURE_SECRET,
                workerFactory: createInMemoryWorker,
            }),
            openDocument({
                range: makeRange(),
                readerWasm: readerModule,
                tileWasm: tileModule,
                password: PASSWORD_FIXTURE_SECRET,
                workerFactory: createInMemoryWorker,
            }),
        ]);

        try {
            const snapshots = await Promise.all(
                docs.map(async (doc) => {
                    const [metadata, page] = await Promise.all([doc.getMetadata(), doc.getPage(1)]);
                    const [textContent, rgba] = await Promise.all([
                        page.getTextContent(),
                        page.renderToRGBA({ viewport: page.getViewport({ scale: 1 }) }),
                    ]);
                    // Verify password re-unlock works cleanly after cleanup() closes the cached Rust session.
                    await doc.cleanup();
                    const pageAfterCleanup = await doc.getPage(1);
                    const rgbaAfterCleanup = await pageAfterCleanup.renderToRGBA({
                        viewport: pageAfterCleanup.getViewport({ scale: 1 }),
                    });
                    expect(sha256Hex(rgbaAfterCleanup.data)).toBe(sha256Hex(rgba.data));
                    return {
                        numPages: doc.numPages,
                        isEncrypted: metadata.isEncrypted,
                        text: extractText(textContent),
                        width: rgba.width,
                        height: rgba.height,
                        nonWhite: hasNonWhitePixel(rgba.data),
                        hash: sha256Hex(rgba.data),
                    };
                }),
            );

            const [syncSnap, fileSnap, rangeSnap, workerBlobSnap, workerRangeSnap] = snapshots;
            expect(syncSnap!.numPages).toBeGreaterThanOrEqual(1);
            expect(syncSnap!.isEncrypted).toBe(true);
            expect(syncSnap!.text.length).toBeGreaterThan(0);
            expect(syncSnap!.nonWhite).toBe(true);
            expect(fileSnap).toEqual(syncSnap);
            expect(rangeSnap).toEqual(syncSnap);
            expect(workerBlobSnap).toEqual(syncSnap);
            expect(workerRangeSnap).toEqual(syncSnap);
        } finally {
            await Promise.all(docs.map((doc) => doc.loadingTask.destroy()));
        }
    });

    it('reads non-null outline trees and /Info metadata via getOutline() and getMetadata()', async () => {
        const [outlineDoc, metaDoc] = await Promise.all([
            openDocument({ data: outlineSmokeBytes, readerWasm: readerModule, tileWasm: tileModule }),
            openDocument({ data: metadataPdfBytes, readerWasm: readerModule, tileWasm: tileModule }),
        ]);

        try {
            const [outline, outlineMeta, labels] = await Promise.all([
                outlineDoc.getOutline(),
                outlineDoc.getMetadata(),
                outlineDoc.getPageLabels(),
            ]);
            expect(outline).not.toBeNull();
            expect(outline!.length).toBeGreaterThanOrEqual(2);
            expect(outline![0]!.title.length).toBeGreaterThan(0);
            expect(outline![0]!.pageIndex).toBe(0);
            expect(labels).not.toBeNull();
            expect(outlineMeta.isEncrypted).toBe(false);
            expect(outlineMeta.pdfVersion).toMatch(/^\d+\.\d+$/u);

            const [nullOutline, meta] = await Promise.all([metaDoc.getOutline(), metaDoc.getMetadata()]);
            expect(nullOutline).toBeNull();
            expect(meta.title).toBe('EVB Engine Metadata Spec');
            expect(meta.author).toBe('EVB Authors');
            expect(meta.subject).toBe('Standalone PDF Engine');
            expect(meta.keywords).toContain('wasm');
            expect(meta.creator).toBe('EVB Unit Test');
            expect(meta.producer).toBe('pdf-lib');
            expect(meta.isEncrypted).toBe(false);
            expect(meta.pdfVersion).toMatch(/^\d+\.\d+$/u);
        } finally {
            await Promise.all([outlineDoc.loadingTask.destroy(), metaDoc.loadingTask.destroy()]);
        }

        // Valibot outline schema enforces the 64-level depth ceiling iteratively without stack overflow.
        let nested: Record<string, unknown> = {
            title: 'leaf',
            pageIndex: 0,
            pageYRatio: null,
            namedDest: null,
            bold: false,
            italic: false,
            color: null,
            items: [],
        };
        for (let depth = 0; depth < 66; depth += 1) {
            nested = {
                title: `level-${String(depth)}`,
                pageIndex: 0,
                pageYRatio: null,
                namedDest: null,
                bold: false,
                italic: false,
                color: null,
                items: [nested],
            };
        }
        expect(v.safeParse(PDF_VIEWER_OUTLINE_ITEMS_SCHEMA, [nested]).success).toBe(false);
    });

    it('preserves backwards compatibility with evb-pdf-page-ops.wasm (encrypted.pdf returns code === "encrypted")', async () => {
        const attempts = [
            openDocument({ data: encryptedBytes, readerWasm: legacyPageOpsModule, tileWasm: tileModule }),
            openFile(ENCRYPTED_FIXTURE_PATH, { readerWasm: legacyPageOpsModule, tileWasm: tileModule }),
            openDocument({
                data: encryptedBytes,
                readerWasm: legacyPageOpsModule,
                tileWasm: tileModule,
                workerFactory: createInMemoryWorker,
            }),
        ];

        for (const attempt of attempts) {
            await expect(attempt).rejects.toSatisfy((error: unknown) => error instanceof PdfEngineError && error.code === 'encrypted');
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

    it('computes exact viewport geometry, point transforms, rotations, and PDF.js-compatible clone() dontFlip reset semantics', () => {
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

        // Negative & >360 rotations normalize cleanly; clone() resets dontFlip to false by default (matching PDF.js).
        const neg = createPdfPageViewport({ viewBox, scale: 1, rotation: -90, dontFlip: true });
        expect(neg.width).toBe(300);
        expect(neg.height).toBe(200);
        const cloned = neg.clone({ scale: 1.5 });
        expect(cloned.width).toBe(450);
        expect(cloned.height).toBe(300);
        expect(cloned.dontFlip).toBe(false);
        expect(neg.clone({ scale: 1.5, dontFlip: true }).dontFlip).toBe(true);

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

        // Typed PdfEngineError('needs-password') survives worker boundary.
        await expect(
            openDocument({
                data: passwordProtectedBytes,
                readerWasm: readerModule,
                tileWasm: tileModule,
                workerFactory: createInMemoryWorker,
            }),
        ).rejects.toSatisfy((error: unknown) => error instanceof PdfEngineError && error.code === 'needs-password');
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
