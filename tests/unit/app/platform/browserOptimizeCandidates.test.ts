import { crc32, inflateSync } from 'node:zlib';
import { createPdfPageViewport } from 'evb-pdf-rs';
import type { IPageGeometry } from '@contracts/decodePageGeometry';
import type { IPdfOptimizeOptions } from '@contracts/electronApiDocuments';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireDocumentRef } from '@contracts/documentRef';
import { createRequestId } from '@contracts/shared';

function decodeRgbPng(bytes: Uint8Array) {
    const buf = Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    expect(buf.subarray(0, 8)).toEqual(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
    let offset = 8;
    let width = 0;
    let height = 0;
    let depth = 0;
    let colorType = 0;
    const idatParts: Buffer[] = [];
    while (offset < buf.byteLength) {
        const length = buf.readUInt32BE(offset);
        const type = buf.subarray(offset + 4, offset + 8).toString('ascii');
        const payload = buf.subarray(offset + 8, offset + 8 + length);
        const expectedCrc = buf.readUInt32BE(offset + 8 + length);
        expect(crc32(buf.subarray(offset + 4, offset + 8 + length))).toBe(expectedCrc);
        if (type === 'IHDR') {
            width = payload.readUInt32BE(0);
            height = payload.readUInt32BE(4);
            depth = payload[8]!;
            colorType = payload[9]!;
        } else if (type === 'IDAT') {
            idatParts.push(payload);
        } else if (type === 'IEND') {
            break;
        }
        offset += 12 + length;
    }
    const channels = colorType === 2 ? 3 : colorType === 6 ? 4 : colorType === 0 ? 1 : 0;
    const inflated = inflateSync(Buffer.concat(idatParts));
    const rowBytes = width * channels;
    const data = new Uint8Array(rowBytes * height);
    for (let row = 0; row < height; row += 1) {
        const start = row * (rowBytes + 1);
        expect(inflated[start]).toBe(0);
        data.set(inflated.subarray(start + 1, start + 1 + rowBytes), row * rowBytes);
    }
    return { width, height, channels, depth, data };
}

const WORKING = requireDocumentRef('/browser/working.pdf');

interface IBrowserRenderCall {
    page: number;
    width: number;
    height: number;
    matrix: [number, number, number, number, number, number];
    opaque: boolean;
    slice: { intent: string; box?: string };
}

const DEFAULT_PAGE_GEOMETRY: IPageGeometry = {
    mediaBox: { x: 0, y: 0, width: 612, height: 792 },
    cropBox: null,
    rotation: 0,
    userUnit: 1,
};

const state = vi.hoisted(() => ({
    revision: 'rev-1',
    source: new Uint8Array(),
    sourceBlob: null as Blob | null,
    compacted: new Uint8Array(),
    stored: new Map<string, { bytes: Uint8Array; retention: unknown }>(),
    nextStored: 0,
    runs: [] as Array<{ source: Blob; options: IPdfOptimizeOptions }>,
    holdRun: null as null | ((signal: AbortSignal) => Promise<void>),
    hashed: [] as Blob[],
    published: [] as Array<{
        path: string;
        staged: string;
        revision: unknown;
        target: unknown;
        forbidOverwriteOriginal?: boolean | undefined;
    }>,
    holdPublish: null as null | Promise<void>,
    publishResult: 'saved' as 'saved' | 'cancelled',
    pickCalls: 0,
    pickCanceled: false,
    valid: true,
    pageCount: 2,
    pageGeometry: {
        mediaBox: { x: 0, y: 0, width: 612, height: 792 },
        cropBox: null,
        rotation: 0,
        userUnit: 1,
    } as IPageGeometry,
    holdPreview: null as null | ((signal: AbortSignal) => Promise<void>),
    renders: [] as IBrowserRenderCall[],
    previewPixelFill: 200,
}));

vi.mock('@app/platform/browserDocumentStore', () => ({
    getBrowserDocumentFileName: (ref: string) => ref.split('/').pop(),
    browserDocumentStore: {
        readableRevision: async (_ref: string, expected?: { token: string }) => {
            if (expected && expected.token !== state.revision) {
                throw new Error('stale revision');
            }
            return { blob: state.sourceBlob ?? new Blob([state.source as Uint8Array<ArrayBuffer>]), token: state.revision };
        },
        assertDocumentRevisionCurrent: async (_ref: string, token: string) => {
            if (token !== state.revision) {
                throw new Error('stale revision');
            }
        },
        getSourceRef: async () => requireDocumentRef('/browser/source.pdf'),
        keepsFiles: async () => true,
        createStoredDocument: async (_name: string, data: Blob, options: { retention?: unknown }) => {
            const ref = requireDocumentRef(`/browser/staged-${(state.nextStored += 1)}.pdf`);
            state.stored.set(ref, { bytes: new Uint8Array(await data.arrayBuffer()), retention: options.retention });
            return ref;
        },
        readableBlob: async (ref: string) => new Blob([state.stored.get(ref)!.bytes as Uint8Array<ArrayBuffer>]),
        remove: async (ref: string) => {
            state.stored.delete(ref);
        },
    },
}));

vi.mock('@app/platform/browser/browserStagedArtifact', () => ({
    createBrowserStoreStagedArtifact: async (_store: unknown, ref: string) => ({ path: ref }),
}));

vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({
    runBrowserEngine: async (
        job:
            | { kind: 'optimize'; options: IPdfOptimizeOptions }
            | { kind: 'fingerprint' }
            | { kind: 'pdf-operation'; options: { operation: string; pages?: number[]; payload?: unknown } },
        [source]: [Blob],
        { signal }: { signal?: AbortSignal } = {},
    ) => {
        signal?.throwIfAborted();
        if (job.kind === 'fingerprint') {
            state.hashed.push(source);
            return { output: null, report: { bytes: source.size, sha256: '0'.repeat(64) } };
        }
        if (job.kind === 'pdf-operation') {
            const page = job.options.pages?.[0] ?? 0;
            if (job.options.operation === 'getPageGeometry') {
                if (page < 1 || page > state.pageCount) {
                    throw Object.assign(new Error(`Page ${String(page)} is out of range`), { code: 'invalid-request' });
                }
                return {
                    output: null,
                    report: { pageCount: state.pageCount, bytes: 0, appended: false, data: state.pageGeometry },
                };
            }
            if (job.options.operation === 'renderPageTile') {
                const payload = job.options.payload as {
                    width: number;
                    height: number;
                    matrix: [number, number, number, number, number, number];
                    opaque: boolean;
                    slice: { intent: string; box?: string };
                };
                state.renders.push({
                    page,
                    width: payload.width,
                    height: payload.height,
                    matrix: payload.matrix,
                    opaque: payload.opaque,
                    slice: payload.slice,
                });
                if (signal) {
                    await state.holdPreview?.(signal);
                    signal.throwIfAborted();
                }
                const rgba = new Uint8Array(payload.width * payload.height * 4);
                for (let index = 0; index < rgba.byteLength; index += 4) {
                    rgba[index] = state.previewPixelFill;
                    rgba[index + 1] = state.previewPixelFill;
                    rgba[index + 2] = state.previewPixelFill;
                    rgba[index + 3] = 255;
                }
                return {
                    output: new Blob([rgba]),
                    report: { pageCount: 1, bytes: rgba.byteLength, appended: false, data: null },
                };
            }
            throw new Error(`Unexpected browser pdf-operation: ${job.options.operation}`);
        }
        state.runs.push({ source, options: job.options });
        if (signal) {
            await state.holdRun?.(signal);
        }
        const outcome = state.compacted.length >= source.size ? 'not-smaller' : state.valid ? 'ready' : 'invalid';
        return {
            output: outcome === 'ready' ? new Blob([state.compacted.slice()]) : null,
            report: {
                outcome,
                preset: job.options.preset,
                pageCount: state.pageCount,
                optimizedPages: 1,
                originalBytes: source.size,
                optimizedBytes: state.compacted.length,
                validationError: state.valid ? null : 'damaged',
                warnings: [],
                diagnostics: {
                    replacedPages: 0,
                    recompressedImages: 0,
                    flateConvertedImages: 0,
                    losslessJpegStripped: 3,
                    losslessBilevelReencoded: 1,
                    thumbnailsStripped: 0,
                    linearizeRequested: false,
                    changedPageNumbers: [2],
                },
            },
        };
    },
}));

vi.mock('@app/platform/browser-api/browserSaveTargets', () => ({
    savePdfAsFromWorkingCopy: async (
        path: string,
        options: { stagedOutput: { path: string }; forbidOverwriteOriginal?: boolean },
        revision: { expectedDocumentRevisionToken: unknown },
        publication: { target: unknown },
    ) => {
        await state.holdPublish;
        state.published.push({
            path,
            staged: options.stagedOutput.path,
            revision: revision.expectedDocumentRevisionToken,
            target: publication.target,
            forbidOverwriteOriginal: options.forbidOverwriteOriginal,
        });
        return state.publishResult === 'saved' ? requireDocumentRef('/browser/saved.pdf') : null;
    },
}));

vi.mock('@app/platform/browser-api/browserFilePickerAdapter', () => ({
    BrowserFileWriteOutcomeError: class extends Error {
        externalWriteCommitted = false;
    },
    pickSaveTarget: async (options: { suggestedName: string }) => {
        state.pickCalls += 1;
        return { canceled: state.pickCanceled, fileName: options.suggestedName, handle: null };
    },
}));

vi.mock('@app/platform/browser-api/documentsMenuCapability', () => ({ emitBrowserPdfOptimizeProgress: () => undefined }));

async function loadOptimizer() {
    return import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
}

async function prepareReady() {
    const { prepareBrowserOptimizedPdfCandidate } = await loadOptimizer();
    const result = await prepareBrowserOptimizedPdfCandidate(WORKING, { preset: 'lossless' }, createRequestId('optimize-test'));
    if (result.outcome !== 'ready') {
        throw new Error(`expected a ready candidate, got ${result.outcome}`);
    }
    return result;
}

describe('browser Optimize PDF candidates', () => {
    beforeEach(() => {
        vi.resetModules();
        state.revision = 'rev-1';
        state.pageCount = 2;
        state.pageGeometry = { ...DEFAULT_PAGE_GEOMETRY };
        state.holdPreview = null;
        state.source = new Uint8Array(1000).fill(7);
        state.sourceBlob = null;
        state.compacted = new Uint8Array(400).fill(3);
        state.stored = new Map();
        state.nextStored = 0;
        state.runs = [];
        state.holdRun = null;
        state.hashed = [];
        state.valid = true;
        state.published = [];
        state.holdPublish = null;
        state.publishResult = 'saved';
        state.pickCalls = 0;
        state.pickCanceled = false;
        state.renders = [];
        state.previewPixelFill = 200;
    });

    it('stages one transient candidate per document, bound to its revision, with what changed', async () => {
        const first = await prepareReady();
        expect(first).toMatchObject({
            preset: 'lossless',
            originalBytes: 1000,
            optimizedBytes: 400,
            pageCount: 2,
            optimizedPages: 1,
            validation: { isValid: true },
            diagnostics: {
                losslessJpegStripped: 3,
                losslessBilevelReencoded: 1,
                linearizeRequested: false,
                changedPageNumbers: [2],
            },
        });
        expect([...state.stored.values()]).toEqual([{ bytes: state.compacted, retention: 'transient' }]);
        expect(state.renders).toEqual([]);
        expect(state.hashed).toHaveLength(1);

        const second = await prepareReady();
        // Preparing again replaces the document's candidate.
        expect(state.stored.size).toBe(1);
        const { saveBrowserOptimizedPdfCandidate, discardBrowserOptimizedPdfCandidate } = await loadOptimizer();
        await expect(saveBrowserOptimizedPdfCandidate(WORKING, first.candidateId)).rejects.toThrow('no longer available');
        await expect(discardBrowserOptimizedPdfCandidate(first.candidateId)).resolves.toBe(false);
        await expect(discardBrowserOptimizedPdfCandidate(second.candidateId)).resolves.toBe(true);
        expect(state.stored.size).toBe(0);
        await expect(discardBrowserOptimizedPdfCandidate(second.candidateId)).resolves.toBe(false);
    });

    it('returns not-smaller with sizes and diagnostics and stages nothing', async () => {
        state.compacted = new Uint8Array(1000);
        const { prepareBrowserOptimizedPdfCandidate } = await loadOptimizer();

        const result = await prepareBrowserOptimizedPdfCandidate(WORKING, { preset: 'lossless' });

        expect(result).toMatchObject({ outcome: 'not-smaller', optimizedBytes: 1000, originalBytes: 1000, validation: null });
        expect(result.diagnostics?.changedPageNumbers).toEqual([2]);
        expect(state.stored.size).toBe(0);
    });

    it('cancels a run in its worker by request ID and resolves cancelled', async () => {
        const started = Promise.withResolvers<AbortSignal>();
        state.holdRun = (signal) => {
            started.resolve(signal);
            return new Promise((_resolve, reject) => signal.addEventListener('abort', () => reject(signal.reason), { once: true }));
        };
        const { prepareBrowserOptimizedPdfCandidate, cancelBrowserPdfOptimize } = await loadOptimizer();
        const requestId = createRequestId('optimize-cancel');

        const pending = prepareBrowserOptimizedPdfCandidate(WORKING, { preset: 'lossless' }, requestId);
        const passSignal = await started.promise;
        expect(cancelBrowserPdfOptimize(requestId)).toEqual({ canceled: true });

        await expect(pending).resolves.toMatchObject({ outcome: 'cancelled', validation: null, preset: 'lossless' });
        expect(passSignal.aborted).toBe(true);
        expect(state.stored.size).toBe(0);
        expect(cancelBrowserPdfOptimize(requestId)).toEqual({ canceled: false });
    });

    it('keeps the candidate when the picker is canceled, then publishes it once and discards it', async () => {
        const ready = await prepareReady();
        const { saveBrowserOptimizedPdfCandidate } = await loadOptimizer();
        const stagedRef = [...state.stored.keys()][0];

        await expect(
            saveBrowserOptimizedPdfCandidate(WORKING, ready.candidateId, undefined, { canceled: true, fileName: 'x.pdf', handle: null }),
        ).resolves.toMatchObject({ outcome: 'cancelled', path: null });
        expect(state.published).toEqual([]);
        expect(state.stored.has(stagedRef!)).toBe(true);

        const target = { canceled: false, fileName: 'working-optimized.pdf', handle: null };
        const saved = await saveBrowserOptimizedPdfCandidate(
            WORKING,
            ready.candidateId,
            { expectedDocumentRevisionToken: 'rev-1' as never },
            target,
        );

        expect(saved).toMatchObject({ outcome: 'saved', path: '/browser/saved.pdf', optimizedBytes: 400, preset: 'lossless' });
        expect(state.published).toEqual([{ path: WORKING, staged: stagedRef, revision: 'rev-1', target, forbidOverwriteOriginal: true }]);
        expect(state.stored.size).toBe(0);
        await expect(saveBrowserOptimizedPdfCandidate(WORKING, ready.candidateId, undefined, target)).rejects.toThrow(
            'no longer available',
        );
    });

    it('refuses a save after the document changed and keeps the candidate', async () => {
        const ready = await prepareReady();
        const { saveBrowserOptimizedPdfCandidate } = await loadOptimizer();
        state.revision = 'rev-2';
        const target = { canceled: false, fileName: 'working-optimized.pdf', handle: null };

        await expect(saveBrowserOptimizedPdfCandidate(WORKING, ready.candidateId, undefined, target)).rejects.toThrow('stale revision');
        await expect(
            saveBrowserOptimizedPdfCandidate(WORKING, ready.candidateId, { expectedDocumentRevisionToken: 'rev-2' as never }, target),
        ).rejects.toThrow('changed after it was optimized');
        expect(state.published).toEqual([]);
        expect(state.stored.size).toBe(1);
    });

    it('captures one bounded source page and rejects a stale revision without staging, rewriting, or picking', async () => {
        const { browserOptimizeMethods: methods } = await import('@app/platform/browser-api/browserOptimizeMethods');
        const request = createRequestId('draft');
        const revision = requireDocumentRevisionToken(state.revision);

        const sample = await methods.capturePdfOptimizeDraftSample(WORKING, 2, request, revision);
        expect(sample).toMatchObject({ pageNumber: 2, height: 768, width: 593 });
        const decoded = decodeRgbPng(sample!.png);
        expect([decoded.width, decoded.height, decoded.channels, decoded.depth]).toEqual([593, 768, 3, 8]);
        expect(decoded.data[0]).toBe(200);
        expect(state.renders).toEqual([
            expect.objectContaining({
                page: 2,
                width: 593,
                height: 768,
                opaque: true,
                slice: { intent: 'none' },
            }),
        ]);

        state.revision = 'rev-2';
        await expect(methods.capturePdfOptimizeDraftSample(WORKING, 2, request, revision)).rejects.toThrow('stale revision');
        expect(state.renders).toHaveLength(1);
        expect(state.stored.size).toBe(0);
        expect(state.runs).toEqual([]);
        expect(state.pickCalls).toBe(0);
    });

    it('renders preview pairs through renderPageTile with exact geometry, rotation, UserUnit, and annotation exclusion', async () => {
        state.pageGeometry = {
            mediaBox: { x: -100, y: -50, width: 300, height: 300 },
            cropBox: { x: -64, y: -14, width: 228, height: 192 },
            rotation: 90,
            userUnit: 2,
        };
        const ready = await prepareReady();
        const { renderBrowserOptimizedPdfPreviewPair, discardBrowserOptimizedPdfCandidate } = await loadOptimizer();

        const pair = await renderBrowserOptimizedPdfPreviewPair(WORKING, ready.candidateId, 1);
        expect(pair).not.toBeNull();
        expect(pair!.pageNumber).toBe(1);
        expect(pair!.originalPng.byteLength + pair!.optimizedPng.byteLength).toBeLessThanOrEqual(4 * 1024 * 1024);
        const originalDecoded = decodeRgbPng(pair!.originalPng);
        const optimizedDecoded = decodeRgbPng(pair!.optimizedPng);
        expect([originalDecoded.width, originalDecoded.height]).toEqual([pair!.width, pair!.height]);
        expect([optimizedDecoded.width, optimizedDecoded.height]).toEqual([pair!.width, pair!.height]);
        // First render attempt uses scale = 1200 / (228 * 2) = 1200 / 456 with exact CropBox + rotation 90 + UserUnit 2.
        const firstAttemptExpected = createPdfPageViewport({
            viewBox: [-64, -14, 164, 178],
            userUnit: 2,
            scale: 1200 / (228 * 2),
            rotation: 90,
        });
        expect(state.renders[0]).toMatchObject({
            page: 1,
            opaque: true,
            slice: { intent: 'none' },
            matrix: firstAttemptExpected.transform,
        });

        // Out-of-range page skips cleanly.
        await expect(renderBrowserOptimizedPdfPreviewPair(WORKING, ready.candidateId, 5)).resolves.toBeNull();
        await discardBrowserOptimizedPdfCandidate(ready.candidateId);
    });

    it('cancels only the matching source capture and aborts the engine call', async () => {
        const { browserOptimizeMethods: methods } = await import('@app/platform/browser-api/browserOptimizeMethods');
        const request = createRequestId('draft');
        const revision = requireDocumentRevisionToken(state.revision);
        const entered = Promise.withResolvers<AbortSignal>();
        const release = Promise.withResolvers<void>();
        state.holdPreview = (signal) => {
            entered.resolve(signal);
            return release.promise;
        };

        const capture = methods.capturePdfOptimizeDraftSample(WORKING, 1, request, revision);
        const signal = await entered.promise;
        await expect(methods.cancelPdfOptimize(request)).resolves.toEqual({ canceled: false });
        expect(signal.aborted).toBe(false);
        await expect(methods.cancelPdfOptimizeDraftSample(request)).resolves.toEqual({ canceled: true });
        expect(signal.aborted).toBe(true);
        release.resolve();
        await expect(capture).resolves.toBeNull();
    });
});

/** A document of `size` bytes that refuses every read: a run may only hand it on, by reference. */
class UnreadableBlob extends Blob {
    private readonly length: number;

    public constructor(length: number) {
        super([]);
        this.length = length;
    }

    public override get size() {
        return this.length;
    }

    private refuse(): never {
        throw new Error('Optimize must never read the document in the window');
    }

    public override arrayBuffer() {
        return this.refuse();
    }

    public override bytes() {
        return this.refuse();
    }

    public override text() {
        return this.refuse();
    }

    public override stream() {
        return this.refuse();
    }

    public override slice() {
        return this.refuse();
    }
}

describe('browser Optimize PDF over store files', () => {
    beforeEach(() => {
        vi.resetModules();
        state.revision = 'rev-1';
        state.source = new Uint8Array(1000).fill(7);
        state.sourceBlob = null;
        state.compacted = new Uint8Array(400).fill(3);
        state.stored = new Map();
        state.nextStored = 0;
        state.runs = [];
        state.holdRun = null;
        state.hashed = [];
        state.valid = true;
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('passes a large snapshot to the engine without reading it in the window', async () => {
        vi.stubGlobal('navigator', { deviceMemory: 0.5 });
        const source = new UnreadableBlob(2 * 1024 ** 3 + 300 * 1024 ** 2);
        state.sourceBlob = source;
        const { prepareBrowserOptimizedPdfCandidate } = await loadOptimizer();

        const result = await prepareBrowserOptimizedPdfCandidate(WORKING, { preset: 'balancedScanned' });

        expect(result).toMatchObject({ outcome: 'ready', originalBytes: source.size, optimizedBytes: 400 });
        expect(state.runs.map((run) => run.source)).toEqual([source]);
        expect(state.stored.size).toBe(1);
    });

    it('keeps nothing for an invalid copy', async () => {
        state.valid = false;
        const { prepareBrowserOptimizedPdfCandidate } = await loadOptimizer();

        await expect(prepareBrowserOptimizedPdfCandidate(WORKING, { preset: 'lossless' })).resolves.toMatchObject({
            outcome: 'invalid',
            validation: { isValid: false },
        });
        expect(state.stored.size).toBe(0);
    });
});

describe('browser Optimize PDF capability methods', () => {
    beforeEach(() => {
        vi.resetModules();
        state.revision = 'rev-1';
        state.source = new Uint8Array(1000).fill(7);
        state.sourceBlob = null;
        state.compacted = new Uint8Array(400).fill(3);
        state.stored = new Map();
        state.runs = [];
        state.holdRun = null;
        state.hashed = [];
        state.valid = true;
        state.published = [];
        state.publishResult = 'saved';
        state.pickCalls = 0;
        state.pickCanceled = false;
    });

    it('passes custom settings through instead of keeping only the preset', async () => {
        const { browserOptimizeMethods } = await import('@app/platform/browser-api/browserOptimizeMethods');

        await browserOptimizeMethods.prepareOptimizedPdfCandidate(WORKING, {
            preset: 'custom',
            settings: { mode: 'lossless', losslessImageOptimization: false, stripThumbnails: true },
        });

        expect(state.runs[0]?.options).toEqual({
            preset: 'custom',
            settings: { mode: 'lossless', losslessImageOptimization: false, stripThumbnails: true },
        });
        await expect(browserOptimizeMethods.prepareOptimizedPdfCandidate(WORKING, { preset: 'fast' as never })).rejects.toThrow(
            'Invalid PDF optimize options',
        );
        await expect(
            browserOptimizeMethods.prepareOptimizedPdfCandidate(WORKING, { preset: 'custom', settings: { maxDpi: 'high' } as never }),
        ).rejects.toThrow('Invalid PDF optimize settings');
    });

    it('opens the Save Copy picker in the calling task and binds the save to its target', async () => {
        const { browserOptimizeMethods } = await import('@app/platform/browser-api/browserOptimizeMethods');
        const ready = await browserOptimizeMethods.prepareOptimizedPdfCandidate(WORKING, { preset: 'lossless' });
        if (ready.outcome !== 'ready') {
            throw new Error('expected a ready candidate');
        }

        state.pickCanceled = true;
        const canceled = browserOptimizeMethods.prepareSaveOptimizedPdfCandidate(WORKING);
        expect(state.pickCalls).toBe(1);
        await expect(canceled).resolves.toBeNull();

        state.pickCanceled = false;
        const selection = browserOptimizeMethods.prepareSaveOptimizedPdfCandidate(WORKING);
        expect(state.pickCalls).toBe(2);
        const save = await selection;
        await expect(save!(WORKING, ready.candidateId)).resolves.toMatchObject({ outcome: 'saved' });
        expect(state.published[0]!.target).toEqual({ canceled: false, fileName: 'working-optimized.pdf', handle: null });
        expect(state.published[0]!.forbidOverwriteOriginal).toBe(true);
    });

    it('forwards explicit consent to remove PDF/A identifiers', async () => {
        const { browserOptimizeMethods } = await import('@app/platform/browser-api/browserOptimizeMethods');
        await browserOptimizeMethods.prepareOptimizedPdfCandidate(WORKING, { preset: 'lossless', removePdfa: true });
        expect(state.runs[0]?.options).toEqual({ preset: 'lossless', removePdfa: true });
    });
});
