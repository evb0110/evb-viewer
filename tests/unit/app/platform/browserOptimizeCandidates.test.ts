import {decode as decodePng, encode as encodePng} from 'fast-png';
import {beforeEach, describe, expect, it, vi} from 'vitest';
import type {IRecompressImagesInstructions} from '@contracts/browserPageOpsWriters';
import {requireDocumentRef} from '@contracts/documentRef';
import {createRequestId} from '@contracts/shared';
import {PDF_OPTIMIZE_PREVIEW_MAX_BYTES, PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION} from '@contracts/electronApiDocuments';

const WORKING = requireDocumentRef('/browser/working.pdf');

const state = vi.hoisted(() => ({
    revision: 'rev-1',
    source: new Uint8Array(),
    sourceBlob: null as Blob | null,
    compacted: new Uint8Array(),
    stored: new Map<string, {bytes: Uint8Array; retention: unknown}>(),
    nextStored: 0,
    recompress: [] as Array<{instructions: IRecompressImagesInstructions; signal?: AbortSignal}>,
    holdRecompress: null as null | ((signal: AbortSignal) => Promise<void>),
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
    renders: [] as Array<{scale: number; annotationMode: number; width?: number; height?: number}>,
    /** Bytes the canvas encoder returns for a preview of this size; a real PNG when null. */
    previewPngBytes: null as null | ((width: number, height: number) => number),
}));

vi.mock('@app/platform/browser-api/browserPdfjsDocumentInit', () => ({
    createPdfjsDocumentInit: () => {
        throw new Error('a lossless run opens no PDF.js document');
    },
    getPdfjsLib: async () => {
        throw new Error('a lossless run opens no PDF.js document');
    },
}));

vi.mock('@app/platform/browserDocumentStore', () => ({
    getBrowserDocumentFileName: (ref: string) => ref.split('/').pop(),
    browserDocumentStore: {
        readableRevision: async (ref: string, expected?: {token: string}) => {
            if (expected && expected.token !== state.revision) {
                throw new Error('stale revision');
            }
            return {blob: state.sourceBlob ?? new Blob([state.source as Uint8Array<ArrayBuffer>]), token: state.revision};
        },
        assertDocumentRevisionCurrent: async (_ref: string, token: string) => {
            if (token !== state.revision) {
                throw new Error('stale revision');
            }
        },
        getSourceRef: async () => requireDocumentRef('/browser/source.pdf'),
        createStoredDocument: async (_name: string, bytes: Uint8Array, options: {retention?: unknown}) => {
            const ref = requireDocumentRef(`/browser/staged-${(state.nextStored += 1)}.pdf`);
            state.stored.set(ref, {bytes, retention: options.retention});
            return ref;
        },
        readableBlob: async (ref: string) => new Blob([state.stored.get(ref)!.bytes as Uint8Array<ArrayBuffer>]),
        remove: async (ref: string) => {
            state.stored.delete(ref);
        },
    },
}));

vi.mock('@app/platform/browser/browserStagedArtifact', () => ({
    createBrowserStoreStagedArtifact: async (_store: unknown, ref: string) => ({path: ref}),
    sha256Hex: async () => '0'.repeat(64),
}));

vi.mock('@app/platform/browser-api/browserPdfValidation', () => ({
    analyzeBrowserPdfConformance: async () => ({isSigned: false, isEncrypted: false}),
    analyzeBrowserPdfConformanceData: async () => ({isSigned: false, isEncrypted: false}),
    validateBrowserPdfData: async () => ({isValid: true, tool: 'qpdf', errors: [], warnings: []}),
}));

vi.mock('@pdf-core/pdfConformanceHelpers', () => ({getPdfLosslessOptimizationSkipReason: () => null}));

vi.mock('@app/platform/browser-api/browserSaveTargets', () => ({
    finishBrowserPdfOptimizeCandidate: async () => state.compacted,
    savePdfAsFromWorkingCopy: async (
        path: string,
        options: {stagedOutput: {path: string}; forbidOverwriteOriginal?: boolean},
        revision: {expectedDocumentRevisionToken: unknown},
        publication: {target: unknown},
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
    pickSaveTarget: async (options: {suggestedName: string}) => {
        state.pickCalls += 1;
        return {canceled: state.pickCanceled, fileName: options.suggestedName, handle: null};
    },
}));

vi.mock('@app/platform/browser-api/documentsMenuCapability', () => ({emitBrowserPdfOptimizeProgress: () => undefined}));

vi.mock('@app/platform/browser-api/browserPageOpsCore', () => ({
    readPdfPageCount: async () => 2,
    inspectPdfOptimize: async () => {
        throw new Error('not used');
    },
    classifyPdfPageImages: async () => {
        throw new Error('a lossless run classifies nothing');
    },
    replacePdfPageImages: async () => {
        throw new Error('a lossless run replaces nothing');
    },
    recompressPdfImages: async (_data: Uint8Array, instructions: IRecompressImagesInstructions, options: {signal?: AbortSignal}) => {
        state.recompress.push({instructions, ...(options.signal ? {signal: options.signal} : {})});
        await state.holdRecompress?.(options.signal!);
        return {
            data: new Uint8Array(),
            pageCount: 2,
            report: {
                format: 'evb-pdf-recompress-images',
                images: [],
                pages: [2],
                summary: {
                    jpegRecompressed: 0,
                    flateConverted: 0,
                    losslessJpegStripped: 3,
                    losslessBilevelReencoded: 1,
                    thumbnailsStripped: 0,
                    notSmaller: 0,
                    unsupported: 0,
                },
            },
        };
    },
}));

vi.mock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
    loadBrowserPdfjsDocument: async () => ({
        numPages: 2,
        loadingTask: {destroy: async () => undefined},
        getPage: async () => ({
            getViewport: ({scale}: {scale: number}) => ({width: 612 * scale, height: 792 * scale, scale}),
            cleanup: () => undefined,
        }),
    }),
}));

vi.mock('@app/platform/browser-api/browserPdfRaster', () => ({
    renderBrowserPdfRaster: async (
        _page: unknown,
        viewport: {width: number; height: number; scale: number},
        _signal: AbortSignal,
        options: {annotationMode: number; region?: {width: number; height: number}},
    ) => {
        state.renders.push({scale: viewport.scale, annotationMode: options.annotationMode});
        const width = options.region?.width ?? Math.ceil(viewport.width);
        const height = options.region?.height ?? Math.ceil(viewport.height);
        const header = new TextEncoder().encode(`P6\n${width} ${height}\n255\n`);
        const image = new Uint8Array(header.byteLength + width * height * 3).fill(200);
        image.set(header);
        return {image};
    },
    streamBrowserPdfRasterTiles: async (
        _page: unknown,
        viewport: {scale: number},
        _signal: AbortSignal,
        options: {
            annotationMode: number;
            region: {width: number; height: number};
            onTile: (tile: unknown, canvas: HTMLCanvasElement) => Promise<void>;
        },
    ) => {
        const {width, height} = options.region;
        state.renders.push({scale: viewport.scale, annotationMode: options.annotationMode, width, height});
        const canvas = {
            width,
            height,
            toBlob(callback: (blob: Blob | null) => void, type: string) {
                const bytes =
                    state.previewPngBytes === null
                        ? encodePng({width, height, data: new Uint8Array(width * height * 3).fill(200), channels: 3, depth: 8})
                        : new Uint8Array(state.previewPngBytes(width, height));
                callback(new Blob([bytes as Uint8Array<ArrayBuffer>], {type}));
            },
        };
        await options.onTile({}, canvas as unknown as HTMLCanvasElement);
        return {width, height, tileCount: 1};
    },
}));

async function loadOptimizer() {
    return import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
}

async function prepareReady() {
    const {prepareBrowserOptimizedPdfCandidate} = await loadOptimizer();
    const result = await prepareBrowserOptimizedPdfCandidate(WORKING, {preset: 'lossless'}, createRequestId('optimize-test'));
    if (result.outcome !== 'ready') {
        throw new Error(`expected a ready candidate, got ${result.outcome}`);
    }
    return result;
}

describe('browser Optimize PDF candidates', () => {
    beforeEach(() => {
        vi.resetModules();
        state.revision = 'rev-1';
        state.source = new Uint8Array(1000).fill(7);
        state.sourceBlob = null;
        state.compacted = new Uint8Array(400).fill(3);
        state.stored = new Map();
        state.nextStored = 0;
        state.recompress = [];
        state.holdRecompress = null;
        state.published = [];
        state.holdPublish = null;
        state.publishResult = 'saved';
        state.pickCalls = 0;
        state.pickCanceled = false;
        state.renders = [];
        state.previewPngBytes = null;
    });

    it('stages one transient candidate per document, bound to its revision, with what changed', async () => {
        const first = await prepareReady();
        expect(first).toMatchObject({
            preset: 'lossless',
            originalBytes: 1000,
            optimizedBytes: 400,
            pageCount: 2,
            optimizedPages: 1,
            validation: {isValid: true},
            diagnostics: {
                losslessJpegStripped: 3,
                losslessBilevelReencoded: 1,
                linearizeRequested: false,
                changedPageNumbers: [2],
            },
        });
        expect([...state.stored.values()]).toEqual([{bytes: state.compacted, retention: 'transient'}]);

        const second = await prepareReady();
        // Preparing again replaces the document's candidate.
        expect(state.stored.size).toBe(1);
        const {saveBrowserOptimizedPdfCandidate, discardBrowserOptimizedPdfCandidate} = await loadOptimizer();
        await expect(saveBrowserOptimizedPdfCandidate(WORKING, first.candidateId)).rejects.toThrow('no longer available');
        await expect(discardBrowserOptimizedPdfCandidate(first.candidateId)).resolves.toBe(false);
        await expect(discardBrowserOptimizedPdfCandidate(second.candidateId)).resolves.toBe(true);
        expect(state.stored.size).toBe(0);
        await expect(discardBrowserOptimizedPdfCandidate(second.candidateId)).resolves.toBe(false);
    });

    it('returns not-smaller with sizes and diagnostics and stages nothing', async () => {
        state.compacted = new Uint8Array(1000);
        const {prepareBrowserOptimizedPdfCandidate} = await loadOptimizer();

        const result = await prepareBrowserOptimizedPdfCandidate(WORKING, {preset: 'lossless'});

        expect(result).toMatchObject({outcome: 'not-smaller', optimizedBytes: 1000, originalBytes: 1000, validation: null});
        expect(result.diagnostics?.changedPageNumbers).toEqual([2]);
        expect(state.stored.size).toBe(0);
    });

    it('cancels a run in its worker by request ID and resolves cancelled', async () => {
        const started = Promise.withResolvers<AbortSignal>();
        state.holdRecompress = (signal) => {
            started.resolve(signal);
            return new Promise((_resolve, reject) => signal.addEventListener('abort', () => reject(signal.reason), {once: true}));
        };
        const {prepareBrowserOptimizedPdfCandidate, cancelBrowserPdfOptimize} = await loadOptimizer();
        const requestId = createRequestId('optimize-cancel');

        const pending = prepareBrowserOptimizedPdfCandidate(WORKING, {preset: 'lossless'}, requestId);
        const passSignal = await started.promise;
        expect(cancelBrowserPdfOptimize(requestId)).toEqual({canceled: true});

        await expect(pending).resolves.toMatchObject({outcome: 'cancelled', validation: null, preset: 'lossless'});
        expect(passSignal.aborted).toBe(true);
        expect(state.stored.size).toBe(0);
        expect(cancelBrowserPdfOptimize(requestId)).toEqual({canceled: false});
    });

    it('keeps the candidate when the picker is canceled, then publishes it once and discards it', async () => {
        const ready = await prepareReady();
        const {saveBrowserOptimizedPdfCandidate} = await loadOptimizer();
        const stagedRef = [...state.stored.keys()][0];

        await expect(
            saveBrowserOptimizedPdfCandidate(WORKING, ready.candidateId, undefined, {canceled: true, fileName: 'x.pdf', handle: null}),
        ).resolves.toMatchObject({outcome: 'cancelled', path: null});
        expect(state.published).toEqual([]);
        expect(state.stored.has(stagedRef!)).toBe(true);

        const target = {canceled: false, fileName: 'working-optimized.pdf', handle: null};
        const saved = await saveBrowserOptimizedPdfCandidate(
            WORKING,
            ready.candidateId,
            {expectedDocumentRevisionToken: 'rev-1' as never},
            target,
        );

        expect(saved).toMatchObject({outcome: 'saved', path: '/browser/saved.pdf', optimizedBytes: 400, preset: 'lossless'});
        expect(state.published).toEqual([{path: WORKING, staged: stagedRef, revision: 'rev-1', target, forbidOverwriteOriginal: true}]);
        expect(state.stored.size).toBe(0);
        await expect(saveBrowserOptimizedPdfCandidate(WORKING, ready.candidateId, undefined, target)).rejects.toThrow(
            'no longer available',
        );
    });

    it('refuses a save after the document changed and keeps the candidate', async () => {
        const ready = await prepareReady();
        const {saveBrowserOptimizedPdfCandidate} = await loadOptimizer();
        state.revision = 'rev-2';
        const target = {canceled: false, fileName: 'working-optimized.pdf', handle: null};

        await expect(saveBrowserOptimizedPdfCandidate(WORKING, ready.candidateId, undefined, target)).rejects.toThrow('stale revision');
        await expect(
            saveBrowserOptimizedPdfCandidate(WORKING, ready.candidateId, {expectedDocumentRevisionToken: 'rev-2' as never}, target),
        ).rejects.toThrow('changed after it was optimized');
        expect(state.published).toEqual([]);
        expect(state.stored.size).toBe(1);
    });

    it('saves a candidate once at a time', async () => {
        const ready = await prepareReady();
        const {saveBrowserOptimizedPdfCandidate, discardBrowserOptimizedPdfCandidate} = await loadOptimizer();
        const release = Promise.withResolvers<void>();
        state.holdPublish = release.promise;
        const target = {canceled: false, fileName: 'working-optimized.pdf', handle: null};

        const first = saveBrowserOptimizedPdfCandidate(WORKING, ready.candidateId, undefined, target);
        await expect(saveBrowserOptimizedPdfCandidate(WORKING, ready.candidateId, undefined, target)).rejects.toThrow(
            'already being saved',
        );
        // A candidate being saved is not discarded under it.
        await expect(discardBrowserOptimizedPdfCandidate(ready.candidateId)).resolves.toBe(false);
        release.resolve();
        await expect(first).resolves.toMatchObject({outcome: 'saved'});
        expect(state.published).toHaveLength(1);
    });

    it('renders a capped preview pair of one page without annotations, and null for a page or candidate that is gone', async () => {
        const ready = await prepareReady();
        const {renderBrowserOptimizedPdfPreviewPair, discardBrowserOptimizedPdfCandidate} = await loadOptimizer();
        const {AnnotationMode} = await import('@app/services/pdfjs/runtimeLib');

        const pair = await renderBrowserOptimizedPdfPreviewPair(WORKING, ready.candidateId, 2);

        expect(pair).toMatchObject({pageNumber: 2, height: PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION, width: Math.floor((612 * 1200) / 792)});
        const original = decodePng(pair!.originalPng);
        const optimized = decodePng(pair!.optimizedPng);
        expect([original.width, original.height]).toEqual([pair!.width, pair!.height]);
        expect([optimized.width, optimized.height]).toEqual([pair!.width, pair!.height]);
        expect(state.renders.every((render) => render.annotationMode === AnnotationMode.DISABLE)).toBe(true);

        await expect(renderBrowserOptimizedPdfPreviewPair(WORKING, ready.candidateId, 3)).resolves.toBeNull();
        await discardBrowserOptimizedPdfCandidate(ready.candidateId);
        await expect(renderBrowserOptimizedPdfPreviewPair(WORKING, ready.candidateId, 1)).resolves.toBeNull();
    });

    it('renders a preview pair over the byte cap again smaller, and null once no attempt fits', async () => {
        const ready = await prepareReady();
        const {renderBrowserOptimizedPdfPreviewPair} = await loadOptimizer();
        // Two images at the first size pass the cap; at the next, 0.75 smaller, they fit.
        state.previewPngBytes = (width, height) => width * height * 2;

        const pair = await renderBrowserOptimizedPdfPreviewPair(WORKING, ready.candidateId, 2);

        expect(pair).toMatchObject({pageNumber: 2, width: 695, height: 899});
        expect(pair!.originalPng.byteLength + pair!.optimizedPng.byteLength).toBeLessThanOrEqual(PDF_OPTIMIZE_PREVIEW_MAX_BYTES);
        expect(state.renders.map(({width, height}) => [width, height])).toEqual([
            [927, 1200],
            [927, 1200],
            [695, 899],
            [695, 899],
        ]);

        state.renders = [];
        state.previewPngBytes = () => PDF_OPTIMIZE_PREVIEW_MAX_BYTES;
        await expect(renderBrowserOptimizedPdfPreviewPair(WORKING, ready.candidateId, 2)).resolves.toBeNull();
        expect(state.renders).toHaveLength(8);
    });

    it('refuses a lossy run whose working set would pass the device budget before reading the document', async () => {
        const {resolveBrowserOptimizeMemoryBudgetBytes, prepareBrowserOptimizedPdfCandidate} = await loadOptimizer();
        expect(resolveBrowserOptimizeMemoryBudgetBytes(8)).toBe(2 * 1024 ** 3);
        expect(resolveBrowserOptimizeMemoryBudgetBytes(undefined)).toBe(1024 ** 3);
        expect(resolveBrowserOptimizeMemoryBudgetBytes(0.5)).toBe(512 * 1024 ** 2);
        vi.stubGlobal('navigator', {deviceMemory: 0.5});
        try {
            const failRead = () => {
                throw new Error('Oversized source must be refused before reading bytes');
            };
            state.sourceBlob = {
                size: 129 * 1024 * 1024,
                type: 'application/pdf',
                arrayBuffer: failRead,
                bytes: failRead,
                slice: failRead,
                stream: failRead,
                text: failRead,
            } as unknown as Blob;
            await expect(prepareBrowserOptimizedPdfCandidate(WORKING, {preset: 'balancedScanned'})).rejects.toMatchObject({
                code: 'browser-byte-limit',
            });
            expect(state.recompress).toEqual([]);
        } finally {
            state.sourceBlob = null;
            vi.unstubAllGlobals();
        }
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
        state.recompress = [];
        state.holdRecompress = null;
        state.published = [];
        state.publishResult = 'saved';
        state.pickCalls = 0;
        state.pickCanceled = false;
    });

    it('passes custom settings through instead of keeping only the preset', async () => {
        const {browserOptimizeMethods} = await import('@app/platform/browser-api/browserOptimizeMethods');

        await browserOptimizeMethods.prepareOptimizedPdfCandidate(WORKING, {
            preset: 'custom',
            settings: {mode: 'lossless', losslessImageOptimization: false, stripThumbnails: true},
        });

        expect(state.recompress.map(({instructions}) => instructions)).toEqual([
            {losslessOnly: true, maxByteRatio: 1, stripThumbnails: true, skipPages: [1, 2]},
        ]);
        await expect(browserOptimizeMethods.prepareOptimizedPdfCandidate(WORKING, {preset: 'fast' as never})).rejects.toThrow(
            'Invalid PDF optimize options',
        );
        await expect(
            browserOptimizeMethods.prepareOptimizedPdfCandidate(WORKING, {preset: 'custom', settings: {maxDpi: 'high'} as never}),
        ).rejects.toThrow('Invalid PDF optimize settings');
    });

    it('opens the Save Copy picker in the calling task and binds the save to its target', async () => {
        const {browserOptimizeMethods} = await import('@app/platform/browser-api/browserOptimizeMethods');
        const ready = await browserOptimizeMethods.prepareOptimizedPdfCandidate(WORKING, {preset: 'lossless'});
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
        await expect(save!(WORKING, ready.candidateId)).resolves.toMatchObject({outcome: 'saved'});
        expect(state.published[0]!.target).toEqual({canceled: false, fileName: 'working-optimized.pdf', handle: null});
        expect(state.published[0]!.forbidOverwriteOriginal).toBe(true);
    });
});
