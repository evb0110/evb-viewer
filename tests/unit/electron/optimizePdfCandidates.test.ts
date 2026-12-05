import {randomUUID} from 'node:crypto';
import {existsSync} from 'node:fs';
import {mkdir, mkdtemp, readFile, readdir, rename, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {dirname, join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import type {IPdfOptimizeOptions} from '@contracts/electronApiDocuments';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import type {IPdfOptimizeCandidateFile} from '@electron/features/documents/main/pdfOptimization';
import type {IDocumentsDialogContext} from '@electron/features/documents/documentsContexts';

interface IOptimizeCall {
    sourcePath: string;
    candidatePath: string;
    options: IPdfOptimizeOptions;
    signal: AbortSignal | undefined;
}

const state = vi.hoisted(() => ({
    tempRoot: '',
    sourceFile: '',
    revision: 'drt1:r1',
    openRefs: new Set<string>(),
    pins: new Map<string, string>(),
    releasedPins: [] as string[],
    optimizeCalls: [] as IOptimizeCall[],
    dialogImpl: (async () => null) as () => Promise<string | null>,
    dialogCalls: 0,
    atomicReplaceSources: [] as string[],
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
        optimizeOptions: {signal?: AbortSignal},
    ) => {
        const call = {sourcePath, candidatePath, options, signal: optimizeOptions.signal};
        state.optimizeCalls.push(call);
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
        ensureWorkingCopyDirectory: async (path: string) => state.openRefs.has(path),
        requireOpenDocument: (path: string) => {
            if (!state.openRefs.has(path)) {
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

const candidatesModule = await import('@electron/features/documents/main/optimizePdfCandidates');
const {
    discardOptimizedPdfCandidate,
    getOptimizePdfCandidateStateForTests,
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
    state.dialogImpl = async () => null;
    state.dialogCalls = 0;
    state.atomicReplaceSources = [];
    vi.clearAllMocks();
});

afterEach(async () => {
    await releaseOptimizePdfStateForSender(1);
    await releaseOptimizePdfStateForSender(2);
    await rm(state.tempRoot, {recursive: true, force: true});
});

describe('desktop Optimize candidates', () => {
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
});
