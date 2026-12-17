import { randomFillSync, randomUUID } from 'node:crypto';
import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, readdir, rename, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { crc32, inflateSync } from 'node:zlib';
import { createPdfPageViewport } from 'evb-pdf-rs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { IPageGeometry } from '@contracts/decodePageGeometry';
import type { IPdfOptimizeOptions } from '@contracts/electronApiDocuments';
import { createRequestId } from '@contracts/shared';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import type { IPdfOptimizeCandidateFile } from '@electron/features/documents/main/pdfOptimization';
import type { IDocumentsDialogContext } from '@electron/features/documents/documentsContexts';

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

interface IOptimizeCall {
    sourcePath: string;
    candidatePath: string;
    options: IPdfOptimizeOptions;
    signal: AbortSignal | undefined;
}

interface IRenderTileCall {
    inputPath: string;
    page: number;
    width: number;
    height: number;
    matrix: [number, number, number, number, number, number];
    opaque: boolean;
    slice: { intent: string; box?: string };
    outputPath: string;
    signal: AbortSignal | undefined;
}

const DEFAULT_PAGE_GEOMETRY: IPageGeometry = {
    mediaBox: { x: 0, y: 0, width: 612, height: 792 },
    cropBox: null,
    rotation: 0,
    userUnit: 1,
};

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
    pageCount: 2,
    pageGeometry: {
        mediaBox: { x: 0, y: 0, width: 612, height: 792 },
        cropBox: null,
        rotation: 0,
        userUnit: 1,
    } as IPageGeometry,
    geometryCalls: [] as Array<{ inputPath: string; page: number }>,
    renderRequests: [] as IRenderTileCall[],
    noisyRender: false,
    holdRender: null as null | ((request: IRenderTileCall) => Promise<void>),
}));

const mocks = vi.hoisted(() => ({
    addRecentFile: vi.fn(async () => undefined),
    updateRecentFilesMenu: vi.fn(),
    allowOpenPath: vi.fn(),
    allowExportPath: vi.fn(),
}));

vi.mock('electron', () => ({
    app: { isPackaged: false, isReady: () => true, getPath: () => state.tempRoot, on: vi.fn() },
    BrowserWindow: { fromWebContents: () => null },
    dialog: {},
}));
vi.mock('@electron/utils/appTempDir', () => ({ getAppTempDir: () => state.tempRoot }));
vi.mock('@electron/te', () => ({ te: (key: string) => key }));
vi.mock('@electron/recentFiles', () => ({ addRecentFile: mocks.addRecentFile }));
vi.mock('@electron/menu', () => ({ updateRecentFilesMenu: mocks.updateRecentFilesMenu }));
vi.mock('@electron/file-access/openPathCapabilities', () => ({
    allowOpenPath: mocks.allowOpenPath,
    allowExportPath: mocks.allowExportPath,
}));
vi.mock('@electron/utils/pathValidator', () => ({ isReservedTempPath: () => false }));
vi.mock('@electron/file-access/documentPublication', () => ({ assertDestinationWritable: async () => undefined }));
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
        imageSummary: { imageCount: 2, jpegCount: 2, flateOrRawCount: 0, monochromeCount: 0, minDpi: 300, maxDpi: 300, medianDpi: 300 },
        pageSummary: { scannedEligiblePages: 2, mixedPages: 0, vectorOrTextOnlyPages: 0 },
    }),
}));
vi.mock('@electron/features/documents/main/pdfOptimization', () => ({
    assertPdfOptimizationEligible: async () => ({
        isSigned: false,
        isEncrypted: false,
        isTagged: false,
        pdfaLevel: null,
        hasAcroForm: false,
        hasXfa: false,
        canIncrementalSave: true,
        saveRestrictions: [],
    }),
    optimizePdfCandidateFile: async (
        sourcePath: string,
        candidatePath: string,
        options: IPdfOptimizeOptions,
        optimizeOptions: { signal?: AbortSignal },
    ) => {
        const call = { sourcePath, candidatePath, options, signal: optimizeOptions.signal };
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
            throw Object.assign(new Error('EXDEV: cross-device link not permitted'), { code: 'EXDEV' });
        }
        await rename(sourcePath, targetPath);
    },
}));
vi.mock('@electron/file-access/documentStore', async () => {
    const { enqueueWorkingCopyMutation } = await import('@electron/file-access/workingCopyMutationQueue');
    const staleError = () => Object.assign(new Error('stale revision'), { code: 'STALE_REVISION' });
    return {
        WorkingCopyMaterializationError: class extends Error {},
        ensureWorkingCopyDirectory: async (path: string) => state.openRefs.has(path),
        requireOpenDocument: (path: string, senderId?: number) => {
            if (senderId === 3 || !state.openRefs.has(path)) {
                throw new Error('Working copy path is not managed');
            }
            return {
                ref: path,
                doc: { state: () => ({ destination: state.sourceFile }) },
                admission: {},
            };
        },
        getWorkingCopyRevision: async () => ({ token: state.revision }),
        normalizeExpectedDocumentRevisionToken: (options?: { expectedDocumentRevisionToken?: string | null }) =>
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
vi.mock('@electron/engine', () => ({
    runDesktopEngine: async (
        job: { kind: string; options?: { operation?: string; pages?: number[]; payload?: unknown } },
        inputs: readonly string[],
        options: { outputPath?: string; signal?: AbortSignal } = {},
    ) => {
        if (job.kind !== 'pdf-operation') {
            throw new Error(`Unexpected desktop engine job kind: ${job.kind}`);
        }
        const operation = job.options?.operation;
        const page = job.options?.pages?.[0] ?? 0;
        const inputPath = inputs[0] ?? '';
        options.signal?.throwIfAborted();
        if (operation === 'getPageGeometry') {
            state.geometryCalls.push({ inputPath, page });
            if (page < 1 || page > state.pageCount) {
                throw Object.assign(new Error(`Page ${String(page)} is out of range`), { code: 'invalid-request' });
            }
            return {
                output: null,
                report: { pageCount: state.pageCount, bytes: 0, appended: false, data: state.pageGeometry },
            };
        }
        if (operation === 'renderPageTile') {
            const payload = job.options?.payload as {
                width: number;
                height: number;
                matrix: [number, number, number, number, number, number];
                opaque: boolean;
                slice: { intent: string; box?: string };
            };
            const outputPath = options.outputPath ?? join(state.tempRoot, `tile-${randomUUID()}.rgba`);
            const request: IRenderTileCall = {
                inputPath,
                page,
                width: payload.width,
                height: payload.height,
                matrix: payload.matrix,
                opaque: payload.opaque,
                slice: payload.slice,
                outputPath,
                signal: options.signal,
            };
            state.renderRequests.push(request);
            await state.holdRender?.(request);
            options.signal?.throwIfAborted();
            if (page < 1 || page > state.pageCount) {
                throw Object.assign(new Error(`Page ${String(page)} is out of range`), { code: 'invalid-request' });
            }
            const pixels = new Uint8Array(payload.width * payload.height * 4);
            if (state.noisyRender) {
                // Noise does not compress, so the PNG pair outgrows the cap at full size.
                randomFillSync(pixels);
                for (let index = 3; index < pixels.byteLength; index += 4) {
                    pixels[index] = 255;
                }
            } else {
                for (let index = 0; index < pixels.byteLength; index += 4) {
                    pixels[index] = 230;
                    pixels[index + 1] = 230;
                    pixels[index + 2] = 230;
                    pixels[index + 3] = 255;
                }
            }
            await writeFile(outputPath, pixels);
            return {
                output: outputPath,
                report: { pageCount: 1, bytes: pixels.byteLength, appended: false, data: null },
            };
        }
        throw new Error(`Unexpected desktop pdf-operation: ${String(operation)}`);
    },
}));

const VALID = { isValid: true, tool: 'native', errors: [], warnings: [] } as const;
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
    cancelPdfOptimizeDraftSample,
    capturePdfOptimizeDraftSample,
    discardOptimizedPdfCandidate,
    discardOptimizedPdfCandidatesForDocument,
    getOptimizePdfCandidateStateForTests,
    prepareOptimizedPdfCandidate,
    releaseOptimizePdfStateForSender,
    renderOptimizedPdfPreviewPair,
    saveOptimizedPdfCandidate,
} = candidatesModule;

const DOC = '/documents/doc-1/document.pdf';
const DOC_2 = '/documents/doc-2/document.pdf';

function revisionOptions(token: string) {
    return { expectedDocumentRevisionToken: requireDocumentRevisionToken(token) };
}

function context(senderId = 1): IDocumentsDialogContext {
    return {
        sender: { id: senderId } as IDocumentsDialogContext['sender'],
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
        { preset: 'balancedScanned' },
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
    state.pageCount = 2;
    state.pageGeometry = { ...DEFAULT_PAGE_GEOMETRY };
    state.geometryCalls = [];
    state.renderRequests = [];
    state.noisyRender = false;
    state.holdRender = null;
    vi.clearAllMocks();
});

afterEach(async () => {
    await releaseOptimizePdfStateForSender(1);
    await releaseOptimizePdfStateForSender(2);
    await rm(state.tempRoot, { recursive: true, force: true });
});

describe('desktop Optimize candidates', () => {
    it('renders only the pinned source at 768 px without producing a candidate or opening a picker', async () => {
        const request = createRequestId('draft');
        const revision = requireDocumentRevisionToken(state.revision);
        await expect(capturePdfOptimizeDraftSample(context(3), DOC, 2, request, revision)).rejects.toThrow('not managed');
        await expect(capturePdfOptimizeDraftSample(context(), DOC, 2, request, requireDocumentRevisionToken('old'))).rejects.toThrow(
            'stale revision',
        );
        expect(state.geometryCalls).toHaveLength(0);
        expect(state.renderRequests).toHaveLength(0);

        const draft = await capturePdfOptimizeDraftSample(context(), DOC, 2, request, revision);
        expect(draft).toMatchObject({
            pageNumber: 2,
            width: 594,
            height: 768,
        });
        const decodedDraft = decodeRgbPng(draft!.png);
        expect([decodedDraft.width, decodedDraft.height, decodedDraft.channels, decodedDraft.depth]).toEqual([594, 768, 3, 8]);
        expect(decodedDraft.data[0]).toBe(230);
        expect(decodedDraft.data.at(-1)).toBe(230);
        expect(state.geometryCalls).toHaveLength(1);
        expect(state.renderRequests).toMatchObject([{ page: 2, width: 594, height: 768, opaque: true, slice: { intent: 'none' } }]);
        expect(state.pins.size).toBe(0);
        expect(await readdir(state.tempRoot)).toEqual(['source.pdf']);
        expect(state.optimizeCalls).toHaveLength(0);
        expect(state.dialogCalls).toBe(0);
    });

    it('preserves CropBox, negative origin, rotation, and UserUnit in renderPageTile transforms and skips out-of-range pages', async () => {
        state.pageGeometry = {
            mediaBox: { x: -100, y: -50, width: 300, height: 300 },
            cropBox: { x: -64, y: -14, width: 228, height: 192 },
            rotation: 90,
            userUnit: 2,
        };
        const revision = requireDocumentRevisionToken(state.revision);
        const draft = await capturePdfOptimizeDraftSample(context(), DOC, 1, createRequestId('draft-geo'), revision);
        expect(draft).not.toBeNull();
        expect(Math.max(draft!.width, draft!.height)).toBeLessThanOrEqual(768);
        const expectedViewport = createPdfPageViewport({
            viewBox: [-64, -14, 164, 178],
            userUnit: 2,
            scale: draft!.dpi / 72,
            rotation: 90,
        });
        expect(state.renderRequests).toHaveLength(1);
        expect(state.renderRequests[0]).toMatchObject({
            page: 1,
            width: draft!.width,
            height: draft!.height,
            matrix: expectedViewport.transform,
            opaque: true,
            slice: { intent: 'none' },
        });

        await expect(capturePdfOptimizeDraftSample(context(), DOC, 5, createRequestId('draft-oob'), revision)).resolves.toBeNull();
        expect(state.pins.size).toBe(0);
    });

    it('encodes preview pairs as lossless RGB PNGs and downscales noisy pairs over the byte cap', async () => {
        const ready = await prepareReady();
        const pair = await renderOptimizedPdfPreviewPair(context(), DOC, ready.candidateId, 1);
        expect(pair).not.toBeNull();
        expect([pair!.width, pair!.height]).toEqual([928, 1200]);
        expect(state.renderRequests).toMatchObject([
            { page: 1, width: 928, height: 1200, opaque: true, slice: { intent: 'none' } },
            { page: 1, width: 928, height: 1200, opaque: true, slice: { intent: 'none' } },
        ]);
        const originalDecoded = decodeRgbPng(pair!.originalPng);
        const optimizedDecoded = decodeRgbPng(pair!.optimizedPng);
        expect([originalDecoded.width, originalDecoded.height, originalDecoded.channels, originalDecoded.depth]).toEqual([928, 1200, 3, 8]);
        expect([optimizedDecoded.width, optimizedDecoded.height, optimizedDecoded.channels, optimizedDecoded.depth]).toEqual([
            928, 1200, 3, 8,
        ]);
        expect(originalDecoded.data[0]).toBe(230);
        expect(optimizedDecoded.data.at(-1)).toBe(230);

        state.noisyRender = true;
        const noisyPair = await renderOptimizedPdfPreviewPair(context(), DOC, ready.candidateId, 1);
        expect(noisyPair).not.toBeNull();
        expect(noisyPair!.height).toBeLessThan(1200);
        expect(noisyPair!.originalPng.byteLength + noisyPair!.optimizedPng.byteLength).toBeLessThanOrEqual(4 * 1024 * 1024);
        const noisyDecoded = decodeRgbPng(noisyPair!.originalPng);
        expect([noisyDecoded.width, noisyDecoded.height, noisyDecoded.channels, noisyDecoded.depth]).toEqual([
            noisyPair!.width,
            noisyPair!.height,
            3,
            8,
        ]);
    });

    it.each(['request', 'document', 'sender'])('cancels a draft on %s and retains its pin and scratch until engine exit', async (kind) => {
        const request = createRequestId('draft');
        const revision = requireDocumentRevisionToken(state.revision);
        const rendering = Promise.withResolvers<IRenderTileCall>();
        const releaseRender = Promise.withResolvers<void>();
        state.holdRender = (render) => {
            rendering.resolve(render);
            return releaseRender.promise;
        };

        const capture = capturePdfOptimizeDraftSample(context(), DOC, 1, request, revision);
        const activeRender = await rendering.promise;
        const scratch = dirname(activeRender.outputPath);
        expect(cancelPdfOptimizeDraftSample(context(2), request)).toEqual({ canceled: false });
        expect(activeRender.signal?.aborted).toBe(false);
        if (kind === 'request') {
            expect(cancelPdfOptimizeDraftSample(context(), request)).toEqual({ canceled: true });
        } else if (kind === 'document') {
            await discardOptimizedPdfCandidatesForDocument(1, DOC);
        } else {
            await releaseOptimizePdfStateForSender(1);
        }
        expect(activeRender.signal?.aborted).toBe(true);
        expect(existsSync(scratch)).toBe(true);
        expect(state.pins.size).toBe(1);
        releaseRender.resolve();
        await expect(capture).resolves.toBeNull();
        expect(existsSync(scratch)).toBe(false);
        expect(state.pins.size).toBe(0);
    });

    it('keeps the candidate when the Save dialog is closed, then saves it through a sibling of the target', async () => {
        const ready = await prepareReady();
        const [candidate] = getOptimizePdfCandidateStateForTests().candidates;

        const closed = await saveOptimizedPdfCandidate(context(), DOC, ready.candidateId);
        expect(closed).toMatchObject({ outcome: 'cancelled', path: null, optimizedBytes: 9 });
        expect(existsSync(candidate!.stagedPath)).toBe(true);
        expect(getOptimizePdfCandidateStateForTests().candidates).toHaveLength(1);

        // The target sits on "another volume": a rename from the staged directory would fail with EXDEV.
        const targetDir = join(state.tempRoot, 'other-volume');
        await mkdir(targetDir);
        const targetPath = join(targetDir, 'document-optimized.pdf');
        state.dialogImpl = async () => targetPath;
        const saved = await saveOptimizedPdfCandidate(context(), DOC, ready.candidateId, revisionOptions('drt1:r1'));

        expect(saved).toMatchObject({ outcome: 'saved', path: targetPath, validation: VALID, diagnostics: DIAGNOSTICS });
        expect(await readFile(targetPath, 'utf8')).toBe('optimized');
        expect(dirname(state.atomicReplaceSources[0]!)).toBe(targetDir);
        expect(existsSync(candidate!.stagedPath)).toBe(false);
        expect(await stagedDirs()).toEqual([]);
        expect(state.releasedPins).toContain(candidate!.pinnedRef);
        expect(mocks.addRecentFile).toHaveBeenCalledWith(targetPath);
        expect(mocks.allowOpenPath).toHaveBeenCalledWith(targetPath, expect.anything());
        expect(mocks.allowExportPath).toHaveBeenCalledWith(targetPath, expect.anything());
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
