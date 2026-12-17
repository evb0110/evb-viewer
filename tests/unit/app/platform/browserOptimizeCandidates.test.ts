import type { IPdfOptimizeOptions } from '@contracts/electronApiDocuments';
import { decodePng, encodePng } from '@scripts/lib/raster-io-codec.mjs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireDocumentRef } from '@contracts/documentRef';
import { createRequestId } from '@contracts/shared';

const WORKING = requireDocumentRef('/browser/working.pdf');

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
    holdPreview: null as null | ((signal: AbortSignal) => Promise<void>),
    cleanedPages: 0,
    openedDocuments: 0,
    destroyedDocuments: 0,
    renders: [] as Array<{ scale: number; annotations: 'include' | 'exclude'; width?: number; height?: number }>,
    /** Bytes the canvas encoder returns for a preview of this size; a real PNG when null. */
    previewPngBytes: null as null | ((width: number, height: number) => number),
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
    runBrowserEngine: async ({ options }: { options: IPdfOptimizeOptions }, [source]: [Blob], { signal }: { signal: AbortSignal }) => {
        state.runs.push({ source, options });
        await state.holdRun?.(signal);
        const outcome = state.compacted.length >= source.size ? 'not-smaller' : state.valid ? 'ready' : 'invalid';
        return {
            output: outcome === 'ready' ? new Blob([state.compacted.slice()]) : null,
            report: {
                outcome,
                preset: options.preset,
                pageCount: 2,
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

vi.mock('@app/platform/browser-api/browserPageOpsCore', () => ({
    sha256PdfSourceFile: async (source: Blob) => {
        state.hashed.push(source);
        return { sha256: '0'.repeat(64), byteLength: source.size };
    },
}));

vi.mock('@app/platform/browser-api/loadBrowserPdfDocument', () => ({
    loadBrowserPdfDocument: async () => {
        state.openedDocuments += 1;
        return {
            numPages: 2,
            loadingTask: {
                destroy: async () => {
                    state.destroyedDocuments += 1;
                },
            },
            getPage: async () => ({
                getViewport: ({ scale }: { scale: number }) => ({ width: 612 * scale, height: 792 * scale, scale }),
                cleanup: () => {
                    state.cleanedPages += 1;
                },
            }),
        };
    },
}));

vi.mock('@app/platform/browser-api/browserPdfRaster', () => ({
    renderBrowserPdfRaster: async (
        _page: unknown,
        viewport: { width: number; height: number; scale: number },
        _signal: AbortSignal,
        options: { annotations: 'include' | 'exclude'; region?: { width: number; height: number } },
    ) => {
        state.renders.push({ scale: viewport.scale, annotations: options.annotations });
        const width = options.region?.width ?? Math.ceil(viewport.width);
        const height = options.region?.height ?? Math.ceil(viewport.height);
        const header = new TextEncoder().encode(`P6\n${width} ${height}\n255\n`);
        const image = new Uint8Array(header.byteLength + width * height * 3).fill(200);
        image.set(header);
        return { image };
    },
    streamBrowserPdfRasterTiles: async (
        _page: unknown,
        viewport: { scale: number },
        signal: AbortSignal,
        options: {
            annotations: 'include' | 'exclude';
            region: { width: number; height: number };
            onTile: (tile: unknown, canvas: HTMLCanvasElement) => Promise<void>;
        },
    ) => {
        const { width, height } = options.region;
        state.renders.push({ scale: viewport.scale, annotations: options.annotations, width, height });
        await state.holdPreview?.(signal);
        signal.throwIfAborted();
        const canvas = {
            width,
            height,
            toBlob(callback: (blob: Blob | null) => void, type: string) {
                const bytes =
                    state.previewPngBytes === null
                        ? encodePng({ width, height, data: new Uint8Array(width * height * 3).fill(200), channels: 3, depth: 8 })
                        : new Uint8Array(state.previewPngBytes(width, height));
                callback(new Blob([bytes as Uint8Array<ArrayBuffer>], { type }));
            },
        };
        await options.onTile({}, canvas as unknown as HTMLCanvasElement);
        return { width, height, tileCount: 1 };
    },
}));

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
        state.holdPreview = null;
        state.cleanedPages = 0;
        state.openedDocuments = 0;
        state.destroyedDocuments = 0;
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
            validation: { isValid: true },
            diagnostics: {
                losslessJpegStripped: 3,
                losslessBilevelReencoded: 1,
                linearizeRequested: false,
                changedPageNumbers: [2],
            },
        });
        expect([...state.stored.values()]).toEqual([{ bytes: state.compacted, retention: 'transient' }]);
        expect(state.openedDocuments).toBe(0);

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
        expect(decodePng(sample!.png)).toMatchObject({ height: 768, width: 593 });
        expect(state.renders).toEqual([expect.objectContaining({ height: 768, annotations: 'exclude' })]);
        expect(state.cleanedPages).toBe(1);
        expect(state.destroyedDocuments).toBe(1);

        state.revision = 'rev-2';
        await expect(methods.capturePdfOptimizeDraftSample(WORKING, 2, request, revision)).rejects.toThrow('stale revision');
        expect(state.renders).toHaveLength(1);
        expect(state.stored.size).toBe(0);
        expect(state.runs).toEqual([]);
        expect(state.pickCalls).toBe(0);
    });

    it('cancels only the matching source capture and disposes the raster page and loading task', async () => {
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
        expect(state.cleanedPages).toBe(1);
        expect(state.destroyedDocuments).toBe(1);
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
