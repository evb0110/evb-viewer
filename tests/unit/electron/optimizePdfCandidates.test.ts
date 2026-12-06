import {isCommandCancelGroupCanceled} from '@electron/native-tools/commandCancellationScope';
import {randomFillSync, randomUUID} from 'node:crypto';
import {existsSync} from 'node:fs';
import {mkdir, mkdtemp, readFile, readdir, rename, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {dirname, join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import type {IPdfOptimizeOptions} from '@contracts/electronApiDocuments';
import {createAbortError} from '@contracts/isAbortError';
import {createRequestId} from '@contracts/shared';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {encodePnm} from '@ocr-core/ppmRaster';
import {resolvePdfRasterDimensions} from '@pdf-core/popplerPageGeometry';
import type {IOpenPdfRasterJobOptions, IPdfRasterJob, IPdfRasterPageRequest} from '@electron/pdf/pdfRasterHost';
import type {IPdfOptimizeCandidateFile} from '@electron/features/documents/main/pdfOptimization';
import type {IDocumentsDialogContext} from '@electron/features/documents/documentsContexts';

interface IOptimizeCall {
    sourcePath: string;
    candidatePath: string;
    options: IPdfOptimizeOptions;
    signal: AbortSignal | undefined;
    cancelGroup: string | undefined;
}

const state = vi.hoisted(() => ({
    tempRoot: '',
    sourceFile: '',
    revision: 'drt1:r1',
    openRefs: new Set<string>(),
    pins: new Map<string, string>(),
    releasedPins: [] as string[],
    optimizeCalls: [] as IOptimizeCall[],
    optimizeImpl: null as ((call: IOptimizeCall) => Promise<IPdfOptimizeCandidateFile>) | null,
    dialogImpl: (async () => null) as () => Promise<string | null>,
    dialogCalls: 0,
    atomicReplaceSources: [] as string[],
    rasterOpens: [] as IOpenPdfRasterJobOptions[],
    renderRequests: [] as IPdfRasterPageRequest[],
    noisyRender: false,
    holdRender: null as null | ((request: IPdfRasterPageRequest) => Promise<void>),
    holdClose: null as null | ((scratch: string) => Promise<void>),
}));

const mocks = vi.hoisted(() => ({
    addRecentFile: vi.fn(async () => undefined),
    updateRecentFilesMenu: vi.fn(),
    allowOpenPath: vi.fn(),
}));

vi.mock('electron', () => ({
    app: {isPackaged: false, isReady: () => true, getPath: () => state.tempRoot, on: vi.fn()},
    BrowserWindow: {fromWebContents: () => null},
    dialog: {},
}));
vi.mock('@electron/utils/appTempDir', () => ({getAppTempDir: () => state.tempRoot}));
vi.mock('@electron/te', () => ({te: (key: string) => key}));
vi.mock('@electron/recentFiles', () => ({addRecentFile: mocks.addRecentFile}));
vi.mock('@electron/menu', () => ({updateRecentFilesMenu: mocks.updateRecentFilesMenu}));
vi.mock('@electron/file-access/openPathCapabilities', () => ({allowOpenPath: mocks.allowOpenPath}));
vi.mock('@electron/utils/pathValidator', () => ({isReservedTempPath: () => false}));
vi.mock('@electron/file-access/documentPublication', () => ({assertDestinationWritable: async () => undefined}));
vi.mock('@electron/features/documents/main/documentDialogCommon', () => ({
    showSaveDialogWithExtension: async () => {
        state.dialogCalls += 1;
        return state.dialogImpl();
    },
}));
vi.mock('@electron/features/documents/main/handleOptimizePdfAsCopy', () => ({
    createOptimizeProgressReporter: () => () => undefined,
    getSuggestedOptimizeName: () => 'document-optimized.pdf',
}));
vi.mock('@electron/features/documents/main/pdfOptimizationPasses', () => ({
    inspectPdfOptimize: async () => ({
        format: 'evb-pdf-inspect-optimize',
        pageCount: 2,
        bytesBreakdown: {
            jpegImages: 60,
            flateOrRawImages: 0,
            monochromeImages: 0,
            otherImages: 0,
            fonts: 10,
            contentStreams: 10,
            thumbnails: 0,
            other: 20,
        },
        isPartial: false,
        imageSummary: {imageCount: 2, jpegCount: 2, flateOrRawCount: 0, monochromeCount: 0, minDpi: 300, maxDpi: 300, medianDpi: 300},
        pageSummary: {scannedEligiblePages: 2, mixedPages: 0, vectorOrTextOnlyPages: 0},
    }),
}));
vi.mock('@electron/features/documents/main/pdfOptimization', () => ({
    normalizePdfOptimizeOptions: (value: IPdfOptimizeOptions) => value,
    assertPdfOptimizationEligible: async () => undefined,
    optimizePdfCandidateFile: async (
        sourcePath: string,
        candidatePath: string,
        options: IPdfOptimizeOptions,
        optimizeOptions: {signal?: AbortSignal; cancelGroup?: string},
    ) => {
        const call = {sourcePath, candidatePath, options, signal: optimizeOptions.signal, cancelGroup: optimizeOptions.cancelGroup};
        state.optimizeCalls.push(call);
        if (state.optimizeImpl) {
            return state.optimizeImpl(call);
        }
        return writeReadyCandidate(call);
    },
}));
vi.mock('@electron/utils/atomicReplace', () => ({
    makeSiblingTempPath: (targetPath: string) => join(dirname(targetPath), `.${randomUUID().slice(0, 16)}.tmp`),
    // Models two volumes: a rename only works within one directory tree here.
    atomicReplace: async (sourcePath: string, targetPath: string) => {
        state.atomicReplaceSources.push(sourcePath);
        if (dirname(sourcePath) !== dirname(targetPath)) {
            throw Object.assign(new Error('EXDEV: cross-device link not permitted'), {code: 'EXDEV'});
        }
        await rename(sourcePath, targetPath);
    },
}));
vi.mock('@electron/file-access/documentStore', async () => {
    const {enqueueWorkingCopyMutation} = await import('@electron/file-access/workingCopyMutationQueue');
    const staleError = () => Object.assign(new Error('stale revision'), {code: 'STALE_REVISION'});
    return {
        WorkingCopyMaterializationError: class extends Error {},
        ensureWorkingCopyDirectory: async (path: string) => state.openRefs.has(path),
        requireOpenDocument: (path: string, senderId?: number) => {
            if (senderId === 3 || !state.openRefs.has(path)) {
                throw new Error('Working copy path is not managed');
            }
            return {
                ref: path,
                doc: {state: () => ({destination: state.sourceFile})},
                admission: {},
            };
        },
        getWorkingCopyRevision: async () => ({token: state.revision}),
        normalizeExpectedDocumentRevisionToken: (options?: {expectedDocumentRevisionToken?: string | null}) =>
            options?.expectedDocumentRevisionToken ?? null,
        assertWorkingCopyRevisionCurrent: async (_path: string, token: string) => {
            if (token !== state.revision) {
                throw staleError();
            }
        },
        // The real pin also takes one short turn of the document's queue.
        pinOpenDocumentRevision: (path: string, token: string) =>
            enqueueWorkingCopyMutation(path, async () => {
                if (token !== state.revision) {
                    throw staleError();
                }
                const ref = join(state.tempRoot, 'pins', `${randomUUID()}.pdf`);
                state.pins.set(ref, token);
                return ref;
            }),
        releasePinnedDocumentRevision: async (ref: string) => {
            state.releasedPins.push(ref);
            return state.pins.delete(ref);
        },
        runWithWorkingCopyReadBacking: async (ref: string, operation: (path: string, assert: () => Promise<void>) => Promise<unknown>) => {
            if (!state.pins.has(ref) && !state.openRefs.has(ref)) {
                throw new Error('Pinned document revision is missing or was released');
            }
            return operation(state.sourceFile, async () => undefined);
        },
    };
});
vi.mock('@electron/pdf/pdfRasterHost', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/pdf/pdfRasterHost')>();
    return {
        ...actual,
        openPdfRasterJob: async (options: IOpenPdfRasterJobOptions): Promise<IPdfRasterJob> => {
            state.rasterOpens.push(options);
            const stagedDir = join(options.scratchRoot ?? state.tempRoot, `preview-${state.rasterOpens.length}`);
            await mkdir(stagedDir, {recursive: true});
            return {
                stagedDir,
                probePage: async (request: {page: number}) => {
                    if (request.page > 2) {
                        throw new actual.PdfRasterHostError('probe', 'PAGE_OUT_OF_RANGE', 'no such page');
                    }
                    return {seq: 1, page: request.page, view: [0, 0, 612, 792], userUnit: 1, rotate: 0};
                },
                renderPage: async (request: IPdfRasterPageRequest) => {
                    state.renderRequests.push(request);
                    await state.holdRender?.(request);
                    request.signal?.throwIfAborted();
                    const {widthPx, heightPx} = resolvePdfRasterDimensions(
                        {
                            widthPoints: request.box.widthPoints,
                            heightPoints: request.box.heightPoints,
                            rotation: request.rotation,
                            userUnit: request.userUnit,
                        },
                        request.dpi,
                    );
                    const pixels = new Uint8Array(widthPx * heightPx * 3);
                    if (state.noisyRender) {
                        // Noise does not compress, so the PNG pair outgrows the cap at full size.
                        randomFillSync(pixels);
                    } else {
                        pixels.fill(230);
                    }
                    const outputPath = join(stagedDir, `page-${request.page}.ppm`);
                    await writeFile(outputPath, encodePnm(widthPx, heightPx, 3, pixels));
                    return {seq: 1, page: request.page, outputPath, width: widthPx, height: heightPx, channels: 3};
                },
                close: async () => {
                    await state.holdClose?.(stagedDir);
                    await rm(stagedDir, {recursive: true, force: true});
                    return {terminationProven: true, closeDurationMs: 0, scratchRemoved: true, stagedDir};
                },
                cleanupStagedOutputs: async () => undefined,
            } as unknown as IPdfRasterJob;
        },
    };
});

const VALID = {isValid: true, tool: 'qpdf', errors: [], warnings: []} as const;
const DIAGNOSTICS = {
    replacedPages: 1,
    recompressedImages: 1,
    flateConvertedImages: 0,
    losslessJpegStripped: 0,
    losslessBilevelReencoded: 0,
    thumbnailsStripped: 0,
    linearizeRequested: false,
    changedPageNumbers: [1],
};

async function writeReadyCandidate(call: IOptimizeCall): Promise<IPdfOptimizeCandidateFile> {
    await writeFile(call.candidatePath, 'optimized');
    return {
        outcome: 'ready',
        preset: call.options.preset,
        originalBytes: 100,
        optimizedBytes: 9,
        optimizedPages: 1,
        pageCount: 2,
        validation: VALID,
        diagnostics: DIAGNOSTICS,
    };
}

const {enqueueWorkingCopyMutation} = await import('@electron/file-access/workingCopyMutationQueue');
const candidatesModule = await import('@electron/features/documents/main/optimizePdfCandidates');
const {
    cancelPdfOptimize,
    cancelPdfOptimizeDraftSample,
    capturePdfOptimizeDraftSample,
    discardOptimizedPdfCandidate,
    discardOptimizedPdfCandidatesForDocument,
    getOptimizePdfCandidateStateForTests,
    inspectPdfForOptimization,
    prepareOptimizedPdfCandidate,
    releaseOptimizePdfStateForSender,
    renderOptimizedPdfPreviewPair,
    saveOptimizedPdfCandidate,
} = candidatesModule;

const DOC = '/documents/doc-1/document.pdf';
const DOC_2 = '/documents/doc-2/document.pdf';

function revisionOptions(token: string) {
    return {expectedDocumentRevisionToken: requireDocumentRevisionToken(token)};
}

function context(senderId = 1): IDocumentsDialogContext {
    return {
        sender: {id: senderId} as IDocumentsDialogContext['sender'],
        senderId,
        parentWindow: null,
    };
}

async function stagedDirs() {
    return (await readdir(state.tempRoot)).filter((name) => name.startsWith('pdfExport-') && !name.startsWith('pdfExport-scope-'));
}

async function prepareReady(senderId = 1, path = DOC) {
    const result = await prepareOptimizedPdfCandidate(
        context(senderId),
        path,
        {preset: 'balancedScanned'},
        undefined,
        revisionOptions(state.revision),
    );
    if (result.outcome !== 'ready') {
        throw new Error(`Expected a ready candidate, got ${result.outcome}`);
    }
    return result;
}

beforeEach(async () => {
    state.tempRoot = await mkdtemp(join(tmpdir(), 'optimize-candidates-unit-'));
    state.sourceFile = join(state.tempRoot, 'source.pdf');
    await writeFile(state.sourceFile, 'source-bytes');
    state.revision = 'drt1:r1';
    state.openRefs = new Set([DOC, DOC_2]);
    state.pins = new Map();
    state.releasedPins = [];
    state.optimizeCalls = [];
    state.optimizeImpl = null;
    state.dialogImpl = async () => null;
    state.dialogCalls = 0;
    state.atomicReplaceSources = [];
    state.rasterOpens = [];
    state.renderRequests = [];
    state.noisyRender = false;
    state.holdRender = null;
    state.holdClose = null;
    vi.clearAllMocks();
});

afterEach(async () => {
    await releaseOptimizePdfStateForSender(1);
    await releaseOptimizePdfStateForSender(2);
    await rm(state.tempRoot, {recursive: true, force: true});
});

describe('desktop Optimize candidates', () => {
    it('renders only the pinned source at 768 px without producing a candidate or opening a picker', async () => {
        const request = createRequestId('draft');
        const revision = requireDocumentRevisionToken(state.revision);
        await expect(capturePdfOptimizeDraftSample(context(3), DOC, 2, request, revision)).rejects.toThrow('not managed');
        await expect(capturePdfOptimizeDraftSample(context(), DOC, 2, request, requireDocumentRevisionToken('old'))).rejects.toThrow(
            'stale revision',
        );
        expect(state.rasterOpens).toHaveLength(0);

        await expect(capturePdfOptimizeDraftSample(context(), DOC, 2, request, revision)).resolves.toMatchObject({
            pageNumber: 2,
            width: 594,
            height: 768,
        });
        expect(state.rasterOpens).toHaveLength(1);
        expect(state.renderRequests).toMatchObject([{page: 2, annotations: 'disable'}]);
        expect(state.pins.size).toBe(0);
        expect(await readdir(state.tempRoot)).toEqual(['source.pdf']);
        expect(state.optimizeCalls).toHaveLength(0);
        expect(state.dialogCalls).toBe(0);
    });

    it.each(['request', 'document', 'sender'])(
        'cancels a draft on %s and retains its pin and scratch until renderer close',
        async (kind) => {
            const request = createRequestId('draft');
            const revision = requireDocumentRevisionToken(state.revision);
            const rendering = Promise.withResolvers<IPdfRasterPageRequest>();
            const releaseRender = Promise.withResolvers<void>();
            const closing = Promise.withResolvers<string>();
            const releaseClose = Promise.withResolvers<void>();
            state.holdRender = (render) => {
                rendering.resolve(render);
                return releaseRender.promise;
            };
            state.holdClose = (scratch) => {
                closing.resolve(scratch);
                return releaseClose.promise;
            };

            const capture = capturePdfOptimizeDraftSample(context(), DOC, 1, request, revision);
            const {signal} = await rendering.promise;
            expect(cancelPdfOptimizeDraftSample(context(2), request)).toEqual({canceled: false});
            expect(signal?.aborted).toBe(false);
            if (kind === 'request') {
                expect(cancelPdfOptimizeDraftSample(context(), request)).toEqual({canceled: true});
            } else if (kind === 'document') {
                await discardOptimizedPdfCandidatesForDocument(1, DOC);
            } else {
                await releaseOptimizePdfStateForSender(1);
            }
            expect(signal?.aborted).toBe(true);
            releaseRender.resolve();
            const scratch = await closing.promise;
            expect(existsSync(scratch)).toBe(true);
            expect(state.pins.size).toBe(1);
            releaseClose.resolve();
            await expect(capture).resolves.toBeNull();
            expect(existsSync(scratch)).toBe(false);
            expect(state.pins.size).toBe(0);
        },
    );

    it('inspects the current revision and reports its size', async () => {
        const inspection = await inspectPdfForOptimization(context(), DOC, revisionOptions('drt1:r1'));
        expect(inspection).toMatchObject({pageCount: 2, fileBytes: 'source-bytes'.length, pageSummary: {scannedEligiblePages: 2}});
        expect(inspection).not.toHaveProperty('format');
        await expect(inspectPdfForOptimization(context(), DOC, revisionOptions('drt1:old'))).rejects.toThrow('stale');
    });

    it('prepares from a pinned revision without holding the document mutation queue', async () => {
        const started = Promise.withResolvers<void>();
        const finish = Promise.withResolvers<void>();
        state.optimizeImpl = async (call) => {
            started.resolve();
            await finish.promise;
            return writeReadyCandidate(call);
        };
        const preparing = prepareReady();
        try {
            await started.promise;
            // An edit queued while the candidate renders runs at once.
            await expect(enqueueWorkingCopyMutation(DOC, async () => 'edited')).resolves.toBe('edited');
        } finally {
            finish.resolve();
        }
        const result = await preparing;

        expect(result).toMatchObject({outcome: 'ready', optimizedBytes: 9, diagnostics: DIAGNOSTICS});
        expect(state.optimizeCalls[0]?.sourcePath).toBe(state.sourceFile);
        const [candidate] = getOptimizePdfCandidateStateForTests().candidates;
        expect(candidate).toMatchObject({candidateId: result.candidateId, senderId: 1, documentRef: DOC, revisionToken: 'drt1:r1'});
        expect(state.pins.has(candidate!.pinnedRef)).toBe(true);
        expect(await readFile(candidate!.stagedPath, 'utf8')).toBe('optimized');
        expect(getOptimizePdfCandidateStateForTests().activeRuns).toEqual([]);
    });

    it('keeps the candidate when the Save dialog is closed, then saves it through a sibling of the target', async () => {
        const ready = await prepareReady();
        const [candidate] = getOptimizePdfCandidateStateForTests().candidates;

        const closed = await saveOptimizedPdfCandidate(context(), DOC, ready.candidateId);
        expect(closed).toMatchObject({outcome: 'cancelled', path: null, optimizedBytes: 9});
        expect(existsSync(candidate!.stagedPath)).toBe(true);
        expect(getOptimizePdfCandidateStateForTests().candidates).toHaveLength(1);

        // The target sits on "another volume": a rename from the staged directory would fail with EXDEV.
        const targetDir = join(state.tempRoot, 'other-volume');
        await mkdir(targetDir);
        const targetPath = join(targetDir, 'document-optimized.pdf');
        state.dialogImpl = async () => targetPath;
        const saved = await saveOptimizedPdfCandidate(context(), DOC, ready.candidateId, revisionOptions('drt1:r1'));

        expect(saved).toMatchObject({outcome: 'saved', path: targetPath, validation: VALID, diagnostics: DIAGNOSTICS});
        expect(await readFile(targetPath, 'utf8')).toBe('optimized');
        expect(dirname(state.atomicReplaceSources[0]!)).toBe(targetDir);
        expect(existsSync(candidate!.stagedPath)).toBe(false);
        expect(await stagedDirs()).toEqual([]);
        expect(state.releasedPins).toContain(candidate!.pinnedRef);
        expect(mocks.addRecentFile).toHaveBeenCalledWith(targetPath);
        expect(mocks.allowOpenPath).toHaveBeenCalledWith(targetPath, expect.anything());
        expect(await readdir(targetDir)).toEqual(['document-optimized.pdf']);
        await expect(discardOptimizedPdfCandidate(context(), ready.candidateId)).resolves.toBe(false);
    });

    it('refuses to overwrite the original PDF with an optimized copy', async () => {
        const ready = await prepareReady();
        state.dialogImpl = async () => state.sourceFile;
        await expect(saveOptimizedPdfCandidate(context(), DOC, ready.candidateId)).rejects.toThrow(
            'Cannot overwrite the original PDF with an optimized copy',
        );
        expect(await readFile(state.sourceFile, 'utf8')).toBe('source-bytes');
        expect(getOptimizePdfCandidateStateForTests().candidates).toHaveLength(1);
    });

    it('refuses to save a candidate once the document has moved past its revision', async () => {
        const ready = await prepareReady();
        state.revision = 'drt1:r2';
        await expect(saveOptimizedPdfCandidate(context(), DOC, ready.candidateId)).rejects.toThrow('stale');
        expect(state.dialogCalls).toBe(0);

        state.revision = 'drt1:r1';
        await expect(saveOptimizedPdfCandidate(context(), DOC, ready.candidateId, revisionOptions('drt1:r2'))).rejects.toThrow('stale');

        // An edit made while the Save dialog was open is caught after it closes.
        const targetPath = join(state.tempRoot, 'late.pdf');
        state.dialogImpl = async () => {
            state.revision = 'drt1:r3';
            return targetPath;
        };
        await expect(saveOptimizedPdfCandidate(context(), DOC, ready.candidateId)).rejects.toThrow('stale');
        expect(existsSync(targetPath)).toBe(false);
        expect(getOptimizePdfCandidateStateForTests().candidates).toHaveLength(1);
    });

    it('cancels an active run and removes what it staged', async () => {
        const started = Promise.withResolvers<void>();
        let canceledScope = false;
        state.optimizeImpl = async (call) => {
            started.resolve();
            await new Promise<void>((resolve) => call.signal?.addEventListener('abort', () => resolve(), {once: true}));
            canceledScope = isCommandCancelGroupCanceled(call.cancelGroup);
            throw createAbortError('Optimize canceled');
        };
        const preparing = prepareOptimizedPdfCandidate(context(), DOC, {preset: 'lossless'}, 'optimize-request-1');
        await started.promise;
        expect(getOptimizePdfCandidateStateForTests().activeRuns).toEqual(['1:optimize-request-1']);
        await expect(cancelPdfOptimize(context(2), 'optimize-request-1')).resolves.toEqual({canceled: false});
        await expect(cancelPdfOptimize(context(), 'optimize-request-1')).resolves.toEqual({canceled: true});

        await expect(preparing).resolves.toMatchObject({outcome: 'cancelled', validation: null, preset: 'lossless'});
        expect(canceledScope).toBe(true);
        expect(await stagedDirs()).toEqual([]);
        expect(state.pins.size).toBe(0);
        expect(getOptimizePdfCandidateStateForTests()).toEqual({candidates: [], activeRuns: []});
        await expect(cancelPdfOptimize(context(), 'optimize-request-1')).resolves.toEqual({canceled: false});
    });

    it('removes a run that is not smaller at once', async () => {
        state.optimizeImpl = async (call) => ({
            ...(await writeReadyCandidate(call)),
            outcome: 'not-smaller',
            optimizedBytes: 120,
        });
        await expect(prepareOptimizedPdfCandidate(context(), DOC, {preset: 'lossless'})).resolves.toMatchObject({
            outcome: 'not-smaller',
            optimizedBytes: 120,
            diagnostics: DIAGNOSTICS,
        });
        expect(await stagedDirs()).toEqual([]);
        expect(state.pins.size).toBe(0);
    });

    it('keeps one candidate per window and document, usable only by its window', async () => {
        const first = await prepareReady();
        const firstStaged = getOptimizePdfCandidateStateForTests().candidates[0]!.stagedPath;
        const second = await prepareReady();
        expect(getOptimizePdfCandidateStateForTests().candidates.map((candidate) => candidate.candidateId)).toEqual([second.candidateId]);
        expect(existsSync(firstStaged)).toBe(false);
        await expect(discardOptimizedPdfCandidate(context(), first.candidateId)).resolves.toBe(false);

        await expect(discardOptimizedPdfCandidate(context(2), second.candidateId)).resolves.toBe(false);
        await expect(renderOptimizedPdfPreviewPair(context(2), DOC, second.candidateId, 1)).resolves.toBeNull();
        await expect(saveOptimizedPdfCandidate(context(2), DOC, second.candidateId)).rejects.toThrow('gone');
        await expect(saveOptimizedPdfCandidate(context(), DOC_2, second.candidateId)).rejects.toThrow('gone');
        await expect(discardOptimizedPdfCandidate(context(), second.candidateId)).resolves.toBe(true);
        expect(await stagedDirs()).toEqual([]);
    });

    it('ends a closed window’s runs and removes its candidates', async () => {
        await prepareReady(1, DOC);
        const started = Promise.withResolvers<void>();
        state.optimizeImpl = async (call) => {
            started.resolve();
            await new Promise<void>((resolve) => call.signal?.addEventListener('abort', () => resolve(), {once: true}));
            throw createAbortError('Renderer destroyed');
        };
        const inFlight = prepareOptimizedPdfCandidate(context(), DOC_2, {preset: 'lossless'}, 'optimize-request-2');
        await started.promise;

        await releaseOptimizePdfStateForSender(1);
        await expect(inFlight).resolves.toMatchObject({outcome: 'cancelled'});
        expect(getOptimizePdfCandidateStateForTests()).toEqual({candidates: [], activeRuns: []});
        expect(await stagedDirs()).toEqual([]);
        expect(state.pins.size).toBe(0);
    });

    it('renders the same page of the pinned source and the candidate, without annotations, within the preview bounds', async () => {
        const ready = await prepareReady();
        const [candidate] = getOptimizePdfCandidateStateForTests().candidates;
        const pair = await renderOptimizedPdfPreviewPair(context(), DOC, ready.candidateId, 1);

        expect(pair).not.toBeNull();
        expect(Math.max(pair!.width, pair!.height)).toBeLessThanOrEqual(1200);
        expect([...pair!.originalPng.subarray(0, 4)]).toEqual([0x89, 0x50, 0x4e, 0x47]);
        expect([...pair!.optimizedPng.subarray(0, 4)]).toEqual([0x89, 0x50, 0x4e, 0x47]);
        expect(state.rasterOpens.map((open) => open.sourcePath)).toEqual([state.sourceFile, candidate!.stagedPath]);
        const [originalRender, optimizedRender] = state.renderRequests;
        expect(originalRender).toMatchObject({page: 1, intent: 'display', annotations: 'disable', channels: 3});
        expect(optimizedRender).toMatchObject({
            page: 1,
            dpi: originalRender!.dpi,
            box: originalRender!.box,
            rotation: originalRender!.rotation,
            intent: 'display',
            annotations: 'disable',
        });

        await expect(renderOptimizedPdfPreviewPair(context(), DOC, ready.candidateId, 3)).resolves.toBeNull();
        await expect(renderOptimizedPdfPreviewPair(context(), DOC_2, ready.candidateId, 1)).resolves.toBeNull();
    });

    it('renders a smaller preview once when the pair would exceed the response cap', async () => {
        state.noisyRender = true;
        const ready = await prepareReady();
        const pair = await renderOptimizedPdfPreviewPair(context(), DOC, ready.candidateId, 1);

        expect(pair).not.toBeNull();
        expect(pair!.originalPng.byteLength + pair!.optimizedPng.byteLength).toBeLessThanOrEqual(4 * 1024 * 1024);
        expect(Math.max(pair!.width, pair!.height)).toBeLessThan(1200);
        expect(state.renderRequests).toHaveLength(4);
    });
});
