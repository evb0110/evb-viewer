import { decodePng, encodePng } from '@scripts/lib/raster-io-codec.mjs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { SerializableError } from '@contracts/serializableError';
import type { IRecompressImagesInstructions } from '@contracts/browserPageOpsWriters';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireDocumentRef } from '@contracts/documentRef';
import { createRequestId } from '@contracts/shared';

const WORKING = requireDocumentRef('/browser/working.pdf');

const state = vi.hoisted(() => ({
    revision: 'rev-1',
    source: new Uint8Array(),
    sourceBlob: null as Blob | null,
    compacted: new Uint8Array(),
    /** The revision each recompression pass appends; none by default. */
    appended: new Uint8Array(),
    /** Whether the store gives documents files a worker writes by position. */
    keepsFiles: true,
    stored: new Map<string, { bytes: Uint8Array; retention: unknown }>(),
    /** Store files workers wrote, by the path the store lent them. */
    files: new Map<string, Uint8Array>(),
    nextStored: 0,
    recompress: [] as Array<{ instructions: IRecompressImagesInstructions; signal?: AbortSignal; source: Blob; output: string | null }>,
    holdRecompress: null as null | ((signal: AbortSignal) => Promise<void>),
    qpdf: [] as Array<{ input: Blob; outputFile: string | null }>,
    /** Replaces the qpdf rewrite's answer; it writes `compacted` by default. */
    failQpdf: null as null | ((signal: AbortSignal) => Promise<never>),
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
    validations: [] as Blob[],
    valid: true,
    holdPreview: null as null | ((signal: AbortSignal) => Promise<void>),
    cleanedPages: 0,
    openedDocuments: 0,
    destroyedDocuments: 0,
    renders: [] as Array<{ scale: number; annotationMode: number; width?: number; height?: number }>,
    /** Bytes the canvas encoder returns for a preview of this size; a real PNG when null. */
    previewPngBytes: null as null | ((width: number, height: number) => number),
    pdfaLevel: null as string | null,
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
        keepsFiles: async () => state.keepsFiles,
        createStoredDocument: async (_name: string, bytes: Uint8Array, options: { retention?: unknown }) => {
            const ref = requireDocumentRef(`/browser/staged-${(state.nextStored += 1)}.pdf`);
            state.stored.set(ref, { bytes, retention: options.retention });
            return ref;
        },
        // As the store rewrites a document: a worker fills the file it lends, or the writer returns bytes.
        rewrite: async (ref: string, _token: unknown, write: (source: Blob, output: string | null) => Promise<Uint8Array | undefined>) => {
            const output = state.keepsFiles ? `documents/${ref.split('/').pop()}/r2.pdf` : null;
            const bytes = await write(new Blob([]), output);
            const written = output === null ? bytes : state.files.get(output);
            if (!written || (output !== null && bytes !== undefined)) {
                throw new Error('The rewrite wrote no bytes');
            }
            state.stored.get(ref)!.bytes = written;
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

vi.mock('@app/platform/browser-api/browserPdfValidation', () => ({
    analyzeBrowserPdfConformance: async () => ({
        isSigned: false,
        isEncrypted: false,
        isTagged: false,
        pdfaLevel: state.pdfaLevel,
        hasAcroForm: false,
        hasXfa: false,
        canIncrementalSave: true,
        saveRestrictions: [],
    }),
    analyzeBrowserPdfConformanceData: async (source: Blob) => {
        if (!(source instanceof Blob)) {
            throw new Error('Conformance must read the document by range');
        }
        return {
            isSigned: false,
            isEncrypted: false,
            isTagged: false,
            pdfaLevel: state.pdfaLevel,
            hasAcroForm: false,
            hasXfa: false,
            canIncrementalSave: true,
            saveRestrictions: [],
        };
    },
    validateBrowserPdfFile: async (candidate: Blob) => {
        state.validations.push(candidate);
        return state.valid
            ? { isValid: true, tool: 'qpdf', errors: [], warnings: [] }
            : { isValid: false, tool: 'qpdf', errors: ['damaged'], warnings: [] };
    },
}));

// The qpdf worker writes the rewrite into the store file it is lent, or returns it when it is lent none.
vi.mock('@app/platform/browser-api/browserQpdfEngineClient', () => ({
    runBrowserQpdfOptimizeRewrite: async (input: Blob, _optimize: unknown, options: { outputFile?: string; signal: AbortSignal }) => {
        state.qpdf.push({ input, outputFile: options.outputFile ?? null });
        await state.failQpdf?.(options.signal);
        if (options.outputFile === undefined) {
            return { exitCode: 0, stdout: '', stderr: '', output: state.compacted.slice() };
        }
        state.files.set(options.outputFile, state.compacted.slice());
        return { exitCode: 0, stdout: '', stderr: '', output: new File([state.compacted as Uint8Array<ArrayBuffer>], 'r2.pdf') };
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
    readPdfPageCount: async () => 2,
    inspectPdfOptimize: async () => {
        throw new Error('not used');
    },
    // No scan page qualifies, so a lossy run renders nothing.
    classifyPdfPageImages: async () => ({ format: 'evb-pdf-classify-page-images', pageCount: 2, pages: [] }),
    replacePdfPageImages: async () => {
        throw new Error('no page is replaced');
    },
    sha256PdfSourceFile: async (source: Blob) => {
        state.hashed.push(source);
        return { sha256: '0'.repeat(64), byteLength: source.size };
    },
    // The worker writes the appended revision into the store file it is lent, or returns it when it is lent none.
    recompressPdfImages: async (
        source: Blob,
        instructions: IRecompressImagesInstructions,
        output: string | null,
        options: { signal?: AbortSignal },
    ) => {
        state.recompress.push({ instructions, source, output, ...(options.signal ? { signal: options.signal } : {}) });
        await state.holdRecompress?.(options.signal!);
        if (output !== null) {
            state.files.set(output, state.appended.slice());
        }
        return {
            status: 'written',
            length: state.appended.byteLength,
            ...(output === null ? { data: state.appended.slice() } : {}),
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
        options: { annotationMode: number; region?: { width: number; height: number } },
    ) => {
        state.renders.push({ scale: viewport.scale, annotationMode: options.annotationMode });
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
            annotationMode: number;
            region: { width: number; height: number };
            onTile: (tile: unknown, canvas: HTMLCanvasElement) => Promise<void>;
        },
    ) => {
        const { width, height } = options.region;
        state.renders.push({ scale: viewport.scale, annotationMode: options.annotationMode, width, height });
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
        state.appended = new Uint8Array();
        state.keepsFiles = true;
        state.stored = new Map();
        state.files = new Map();
        state.nextStored = 0;
        state.recompress = [];
        state.holdRecompress = null;
        state.qpdf = [];
        state.failQpdf = null;
        state.hashed = [];
        state.validations = [];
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
        state.holdRecompress = (signal) => {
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
        const { AnnotationMode } = await import('@app/types/pdfDocument');
        const request = createRequestId('draft');
        const revision = requireDocumentRevisionToken(state.revision);

        const sample = await methods.capturePdfOptimizeDraftSample(WORKING, 2, request, revision);
        expect(sample).toMatchObject({ pageNumber: 2, height: 768, width: 593 });
        expect(decodePng(sample!.png)).toMatchObject({ height: 768, width: 593 });
        expect(state.renders).toEqual([expect.objectContaining({ height: 768, annotationMode: AnnotationMode.DISABLE })]);
        expect(state.cleanedPages).toBe(1);
        expect(state.destroyedDocuments).toBe(1);

        state.revision = 'rev-2';
        await expect(methods.capturePdfOptimizeDraftSample(WORKING, 2, request, revision)).rejects.toThrow('stale revision');
        expect(state.renders).toHaveLength(1);
        expect(state.stored.size).toBe(0);
        expect(state.qpdf).toEqual([]);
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

    it('refuses a lossy run whose working set would pass the device budget before reading the document', async () => {
        const { resolveBrowserOptimizeMemoryBudgetBytes, prepareBrowserOptimizedPdfCandidate } = await loadOptimizer();
        expect(resolveBrowserOptimizeMemoryBudgetBytes(8)).toBe(2 * 1024 ** 3);
        expect(resolveBrowserOptimizeMemoryBudgetBytes(undefined)).toBe(1024 ** 3);
        expect(resolveBrowserOptimizeMemoryBudgetBytes(0.5)).toBe(512 * 1024 ** 2);
        vi.stubGlobal('navigator', { deviceMemory: 0.5 });
        // Without store files a pass's output is held in memory, so the budget applies.
        state.keepsFiles = false;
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
            await expect(prepareBrowserOptimizedPdfCandidate(WORKING, { preset: 'balancedScanned' })).rejects.toMatchObject({
                code: 'browser-byte-limit',
            });
            expect(state.recompress).toEqual([]);
        } finally {
            state.sourceBlob = null;
            vi.unstubAllGlobals();
        }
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
        state.appended = new Uint8Array();
        state.keepsFiles = true;
        state.stored = new Map();
        state.files = new Map();
        state.nextStored = 0;
        state.recompress = [];
        state.holdRecompress = null;
        state.qpdf = [];
        state.failQpdf = null;
        state.hashed = [];
        state.validations = [];
        state.valid = true;
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('optimizes a document past the qpdf input ceiling and the memory budget, never reading it in the window', async () => {
        vi.stubGlobal('navigator', { deviceMemory: 0.5 });
        const source = new UnreadableBlob(2 * 1024 ** 3 + 300 * 1024 ** 2);
        state.sourceBlob = source;
        const { prepareBrowserOptimizedPdfCandidate } = await loadOptimizer();

        const result = await prepareBrowserOptimizedPdfCandidate(WORKING, { preset: 'balancedScanned' });

        expect(result).toMatchObject({ outcome: 'ready', originalBytes: source.size, optimizedBytes: 400 });
        expect(state.recompress.map((pass) => pass.source)).toEqual([source, source]);
        expect(state.qpdf.map((pass) => pass.input)).toEqual([source]);
        expect(state.stored.size).toBe(1);
    });

    it.each([
        ['a full store', () => new DOMException("The browser's storage is full", 'QuotaExceededError'), { name: 'QuotaExceededError' }],
        [
            'a stream past wasm32 limits',
            () => new SerializableError({ code: 'too-large', message: 'qpdf exceeded WebAssembly memory or single-stream limits' }),
            { code: 'too-large', message: expect.stringContaining('Optimize PDF could not compact working-optimized.pdf: qpdf exceeded') },
        ],
        [
            'a failed rewrite',
            () => new Error('qpdf exited with code 2: damaged'),
            { message: expect.stringContaining('could not compact') },
        ],
    ])('removes every document the run wrote when the rewrite fails with %s', async (_label, createError, expected) => {
        state.appended = new Uint8Array(30).fill(5);
        state.failQpdf = async () => {
            throw createError();
        };
        const { prepareBrowserOptimizedPdfCandidate } = await loadOptimizer();

        await expect(prepareBrowserOptimizedPdfCandidate(WORKING, { preset: 'lossless' })).rejects.toMatchObject(expected);
        // The appended revision and the candidate were written, and both are gone.
        expect(state.nextStored).toBe(2);
        expect(state.stored.size).toBe(0);
    });

    it('removes every document the run wrote when it is canceled during the rewrite', async () => {
        state.appended = new Uint8Array(30).fill(5);
        const started = Promise.withResolvers<void>();
        state.failQpdf = (signal) => {
            started.resolve();
            return new Promise((_resolve, reject) => signal.addEventListener('abort', () => reject(signal.reason), { once: true }));
        };
        const { prepareBrowserOptimizedPdfCandidate, cancelBrowserPdfOptimize } = await loadOptimizer();
        const requestId = createRequestId('optimize-cancel-rewrite');

        const pending = prepareBrowserOptimizedPdfCandidate(WORKING, { preset: 'lossless' }, requestId);
        await started.promise;
        expect(state.stored.size).toBe(2);
        cancelBrowserPdfOptimize(requestId);

        await expect(pending).resolves.toMatchObject({ outcome: 'cancelled' });
        expect(state.stored.size).toBe(0);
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
        state.appended = new Uint8Array();
        state.keepsFiles = true;
        state.stored = new Map();
        state.files = new Map();
        state.recompress = [];
        state.holdRecompress = null;
        state.qpdf = [];
        state.failQpdf = null;
        state.hashed = [];
        state.validations = [];
        state.valid = true;
        state.published = [];
        state.publishResult = 'saved';
        state.pickCalls = 0;
        state.pickCanceled = false;
        state.pdfaLevel = null;
    });

    it('passes custom settings through instead of keeping only the preset', async () => {
        const { browserOptimizeMethods } = await import('@app/platform/browser-api/browserOptimizeMethods');

        await browserOptimizeMethods.prepareOptimizedPdfCandidate(WORKING, {
            preset: 'custom',
            settings: { mode: 'lossless', losslessImageOptimization: false, stripThumbnails: true },
        });

        expect(state.recompress.map(({ instructions }) => instructions)).toEqual([
            { losslessOnly: true, maxByteRatio: 1, stripThumbnails: true, skipPages: [1, 2] },
        ]);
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

    it('refuses PDF/A without removePdfa and forwards stripPdfa when accepted', async () => {
        const { browserOptimizeMethods } = await import('@app/platform/browser-api/browserOptimizeMethods');
        state.pdfaLevel = 'PDF/A-3B';

        await expect(browserOptimizeMethods.prepareOptimizedPdfCandidate(WORKING, { preset: 'lossless' })).rejects.toThrow(
            /PDF\/A-3B PDF/u,
        );
        expect(state.recompress).toHaveLength(0);

        const ready = await browserOptimizeMethods.prepareOptimizedPdfCandidate(WORKING, {
            preset: 'custom',
            settings: { mode: 'lossless', losslessImageOptimization: false },
            removePdfa: true,
        });
        expect(ready.outcome).toBe('ready');
        expect(state.recompress.map(({ instructions }) => instructions)).toEqual([
            { losslessOnly: true, maxByteRatio: 1, stripThumbnails: false, stripPdfa: true, skipPages: [1, 2] },
        ]);
    });
});
