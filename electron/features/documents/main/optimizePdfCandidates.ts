import { randomUUID } from 'node:crypto';
import { constants } from 'node:fs';
import { copyFile, open, rm, stat } from 'node:fs/promises';
import { join } from 'node:path';
import { pipeline } from 'node:stream/promises';
import { crc32, createDeflate } from 'node:zlib';
import { omit } from 'es-toolkit';
import { createPdfPageViewport } from 'evb-pdf-rs';
import { decodePageGeometry } from '@contracts/decodePageGeometry';
import type {
    IDocumentMutationRevisionOptions,
    IPdfOptimizeCandidateResult,
    IPdfOptimizeDiagnostics,
    IPdfOptimizeDraftSample,
    IPdfOptimizeInspection,
    IPdfOptimizeOptions,
    IPdfOptimizePreviewPair,
    IPdfOptimizeResult,
    TPdfOptimizePreset,
} from '@contracts/electronApiDocuments';
import {
    PDF_OPTIMIZE_DRAFT_MAX_DIMENSION,
    PDF_OPTIMIZE_PREVIEW_MAX_BYTES,
    PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION,
} from '@contracts/electronApiDocuments';
import type { FileOperation } from '@contracts/engine.generated';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { createStaleRevisionError } from '@contracts/documentMutationErrors';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import type { IPdfValidationResult } from '@contracts/pdfConformance';
import { createRequestId, parseRequestId, type TRequestId } from '@contracts/shared';
import { normalizePdfPageRotation, resolvePdfRasterDimensions, type TPdfPageQuarterRotation } from '@pdf-core/popplerPageGeometry';
import { runDesktopEngine } from '@electron/engine';
import {
    assertWorkingCopyRevisionCurrent,
    ensureWorkingCopyDirectory,
    getWorkingCopyRevision,
    normalizeExpectedDocumentRevisionToken,
    pinOpenDocumentRevision,
    releasePinnedDocumentRevision,
    requireOpenDocument,
    runWithWorkingCopyReadBacking,
    WorkingCopyMaterializationError,
} from '@electron/file-access/documentStore';
import {
    captureProtectedSignedOriginalIdentity,
    getProtectedSignedOriginal,
    isSameProtectedSignedOriginalPath,
} from '@electron/features/documents/main/signedOriginalProtection';
import { allowExportPath, allowOpenPath } from '@electron/file-access/openPathCapabilities';
import { assertDestinationWritable } from '@electron/file-access/documentPublication';
import { addRecentFile } from '@electron/recentFiles';
import { updateRecentFilesMenu } from '@electron/menu';
import { te } from '@electron/te';
import { isAbortError } from '@electron/utils/abort';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { atomicReplace, makeSiblingTempPath } from '@electron/utils/atomicReplace';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { normalizeOptionalIpcRequestId } from '@electron/utils/ipcLimits';
import { createManagedScratchTempDir, removeManagedScratchTempDir, usingManagedScratchScope } from '@electron/utils/managedScratchTemp';
import { isReservedTempPath } from '@electron/utils/pathValidator';
import { showSaveDialogWithExtension } from '@electron/features/documents/main/documentDialogCommon';
import { createOptimizeProgressReporter, getSuggestedOptimizeName } from '@electron/features/documents/main/handleOptimizePdfAsCopy';
import { assertPdfOptimizationEligible, optimizePdfCandidateFile } from '@electron/features/documents/main/pdfOptimization';
import { inspectPdfOptimize } from '@electron/features/documents/main/pdfOptimizationPasses';
import type { IDocumentsDialogContext, IDocumentsWebContentsContext } from '@electron/features/documents/documentsContexts';

/**
 * Optimize PDF's staged candidates on desktop. A window prepares a candidate
 * from a pinned revision of its document, outside the document's mutation
 * queue, under an abort controller of its own; the candidate waits in a
 * managed temp directory until the window saves it as a copy, discards it, or
 * goes away. Every candidate and run belongs to the window that started it.
 */

const logger = createLogger('documents-optimizePdfCandidates');
const CANDIDATE_SCRATCH_PREFIX = 'pdfExport-';
const CANDIDATE_FILE_NAME = 'candidate.pdf';
/** A preview never renders finer than this, however small the page. */
const PREVIEW_MAX_DPI = 300;
/** Level 6 keeps scanned preview pair bytes within a few percent of the former encoder, so the 4 MiB cap trips as often as before. */
const PREVIEW_PNG_DEFLATE_LEVEL = 6;
const PREVIEW_RENDER_TIMEOUT_MS = 2 * 60 * 1000;
const PNG_SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
const PNG_ENCODE_BLOCK_BYTES = 1024 * 1024;
/** Pending generated FileOperation union member added alongside this cutover. */
const RENDER_PAGE_TILE_OPERATION = String('renderPageTile') as FileOperation;
/** Engine refusals after which the preview has nothing to show, rather than failing. */
const PREVIEW_SKIPPABLE_ENGINE_CODES = new Set<string>(['invalid-request', 'too-large', 'no-pages']);

interface IStagedOptimizeCandidate {
    candidateId: string;
    senderId: number;
    /** The document's canonical ref, so two spellings of one path find one candidate. */
    documentRef: string;
    /** The pinned revision the candidate was made from, for the preview. */
    pinnedRef: TDocumentRef;
    stagedDir: string;
    stagedPath: string;
    revisionToken: TDocumentRevisionToken;
    preset: TPdfOptimizePreset;
    originalBytes: number;
    optimizedBytes: number;
    optimizedPages: number;
    pageCount: number;
    validation: IPdfValidationResult;
    diagnostics: IPdfOptimizeDiagnostics;
    /** Aborted when the candidate goes, ending a preview in flight. */
    previews: AbortController;
    previewTail: Promise<unknown>;
    saving: boolean;
    /** Saves and previews reading the staged file; it is removed after the last one. */
    readers: number;
    dropped: boolean;
}

interface IActiveOptimizeRun {
    senderId: number;
    documentRef: string | null;
    controller: AbortController;
}

function isDocumentStillOpenWithRef(workingPath: string, senderId: number, expectedRef: string) {
    try {
        return requireOpenDocument(workingPath, senderId).ref === expectedRef;
    } catch {
        return false;
    }
}

const candidates = new Map<string, IStagedOptimizeCandidate>();
const draftCaptures = new Map<string, { senderId: number; documentRef: string; controller: AbortController }>();
const activeRuns = new Map<string, IActiveOptimizeRun>();

function runKey(senderId: number, requestId: string) {
    return `${senderId}:${requestId}`;
}

function requireWorkingPath(workingPath: unknown) {
    const normalized = typeof workingPath === 'string' ? workingPath.trim() : '';
    if (!normalized) {
        throw new Error('Invalid file path');
    }
    return normalized;
}

async function requireManagedWorkingCopy(workingPath: string, senderId: number) {
    if (!(await ensureWorkingCopyDirectory(workingPath, senderId))) {
        throw new Error('Working copy path is not managed');
    }
    return requireOpenDocument(workingPath, senderId);
}

function requireDocumentRef(value: string) {
    const documentRef = parseDocumentRef(value);
    if (documentRef === null) {
        throw new Error('Expected an absolute document ref');
    }
    return documentRef;
}

async function removeStagedDir(stagedDir: string) {
    await removeManagedScratchTempDir(stagedDir, CANDIDATE_SCRATCH_PREFIX, getAppTempDir()).catch((error: unknown) => {
        logger.warn('Could not remove a staged Optimize candidate', { stagedDir, error: getErrorMessage(error) });
    });
}

async function releasePin(pinnedRef: string, senderId: number) {
    await releasePinnedDocumentRevision(pinnedRef, senderId).catch((error: unknown) => {
        logger.debug('Could not release an Optimize source pin', { error: getErrorMessage(error) });
    });
}

/** Forgets a candidate at once; its files go when no save or preview still reads them. */
async function dropCandidate(candidate: IStagedOptimizeCandidate) {
    if (candidates.get(candidate.candidateId) === candidate) {
        candidates.delete(candidate.candidateId);
    }
    if (candidate.dropped) {
        return;
    }
    candidate.dropped = true;
    candidate.previews.abort();
    await releasePin(candidate.pinnedRef, candidate.senderId);
    if (candidate.readers === 0) {
        await removeStagedDir(candidate.stagedDir);
    }
}

async function readCandidate<T>(candidate: IStagedOptimizeCandidate, read: () => Promise<T>) {
    candidate.readers += 1;
    try {
        return await read();
    } finally {
        candidate.readers -= 1;
        if (candidate.dropped && candidate.readers === 0) {
            await removeStagedDir(candidate.stagedDir);
        }
    }
}

function findOwnedCandidate(candidateId: unknown, senderId: number) {
    const candidate = typeof candidateId === 'string' ? candidates.get(candidateId) : undefined;
    return candidate?.senderId === senderId ? candidate : undefined;
}

function candidateSizes(candidate: IStagedOptimizeCandidate) {
    return {
        preset: candidate.preset,
        originalBytes: candidate.originalBytes,
        optimizedBytes: candidate.optimizedBytes,
        optimizedPages: candidate.optimizedPages,
        pageCount: candidate.pageCount,
        diagnostics: candidate.diagnostics,
    };
}

/** Throws unless the document is still at the candidate's revision and, when given, at `expected`. */
async function assertCandidateRevisionCurrent(
    candidate: IStagedOptimizeCandidate,
    workingPath: string,
    expected: TDocumentRevisionToken | null,
) {
    await assertWorkingCopyRevisionCurrent(workingPath, candidate.revisionToken, candidate.senderId);
    if (expected !== null && expected !== candidate.revisionToken) {
        await assertWorkingCopyRevisionCurrent(workingPath, expected, candidate.senderId);
    }
}

/** Where the document's bytes are and what its images and pages are like, read from its current revision. */
export async function inspectPdfForOptimization(
    context: IDocumentsWebContentsContext,
    workingPath: string,
    revisionOptions?: IDocumentMutationRevisionOptions,
): Promise<IPdfOptimizeInspection> {
    const path = requireWorkingPath(workingPath);
    const expected = normalizeExpectedDocumentRevisionToken(revisionOptions);
    await requireManagedWorkingCopy(path, context.senderId);
    if (expected !== null) {
        await assertWorkingCopyRevisionCurrent(path, expected, context.senderId);
    }
    return runWithWorkingCopyReadBacking(
        path,
        async (physicalPath) => {
            // A document Optimize refuses says so here, before the reader picks a preset.
            // PDF/A is inspected normally and returned so the dialog can ask for consent to remove it.
            const conformance = await assertPdfOptimizationEligible(physicalPath, undefined, { allowRemovePdfa: true });
            const [{ size }, report] = await Promise.all([stat(physicalPath), inspectPdfOptimize(physicalPath)]);
            if (expected !== null) {
                await assertWorkingCopyRevisionCurrent(path, expected, context.senderId);
            }
            return { ...omit(report, ['format']), fileBytes: size, pdfaLevel: conformance.pdfaLevel };
        },
        { ownerWebContentsId: context.senderId },
    );
}

function notReadyResult(outcome: 'cancelled', preset: TPdfOptimizePreset): IPdfOptimizeCandidateResult {
    return {
        outcome,
        validation: null,
        preset,
        originalBytes: null,
        optimizedBytes: null,
        optimizedPages: null,
        pageCount: null,
    };
}

/**
 * Optimizes the document's current revision into a staged candidate. Only
 * pinning the revision waits in the document's mutation queue; the run reads
 * the pin, so edits made meanwhile neither wait for it nor reach it.
 */
export async function prepareOptimizedPdfCandidate(
    context: IDocumentsWebContentsContext,
    workingPath: string,
    options: IPdfOptimizeOptions,
    rawRequestId?: string,
    revisionOptions?: IDocumentMutationRevisionOptions,
): Promise<IPdfOptimizeCandidateResult> {
    const path = requireWorkingPath(workingPath);
    const requestId: TRequestId = parseRequestId(normalizeOptionalIpcRequestId(rawRequestId)) ?? createRequestId('pdf-optimize');
    const expected = normalizeExpectedDocumentRevisionToken(revisionOptions);
    const { senderId } = context;
    const key = runKey(senderId, requestId);
    if (activeRuns.has(key)) {
        throw new Error('An Optimize run with this request ID is already running');
    }
    const run: IActiveOptimizeRun = {
        senderId,
        documentRef: null,
        controller: new AbortController(),
    };
    activeRuns.set(key, run);
    const { signal } = run.controller;
    let pinnedRef: TDocumentRef | null = null;
    let stagedDir: string | null = null;
    let stored = false;
    try {
        const entry = await requireManagedWorkingCopy(path, senderId);
        run.documentRef = entry.ref;
        const revisionToken = expected ?? (await getWorkingCopyRevision(path, senderId)).token;
        pinnedRef = await pinOpenDocumentRevision(path, revisionToken, senderId);
        signal.throwIfAborted();
        stagedDir = await createManagedScratchTempDir(CANDIDATE_SCRATCH_PREFIX, getAppTempDir());
        const stagedPath = join(stagedDir, CANDIDATE_FILE_NAME);
        const result = await runWithWorkingCopyReadBacking(
            pinnedRef,
            (sourcePath) =>
                optimizePdfCandidateFile(sourcePath, stagedPath, options, {
                    requestId,
                    signal,
                    onProgress: createOptimizeProgressReporter(context, requestId),
                }),
            { ownerWebContentsId: senderId },
        );
        // A cancel or a closing window that came as the run finished still wins.
        signal.throwIfAborted();
        if (result.outcome !== 'ready' || result.optimizedBytes === null) {
            return {
                outcome: result.outcome === 'ready' ? 'not-smaller' : result.outcome,
                validation: result.validation,
                preset: result.preset,
                originalBytes: result.originalBytes,
                optimizedBytes: result.optimizedBytes,
                optimizedPages: result.optimizedPages,
                pageCount: result.pageCount,
                diagnostics: result.diagnostics,
            };
        }
        const candidate: IStagedOptimizeCandidate = {
            candidateId: randomUUID(),
            senderId,
            documentRef: entry.ref,
            pinnedRef,
            stagedDir,
            stagedPath,
            revisionToken,
            preset: result.preset,
            originalBytes: result.originalBytes,
            optimizedBytes: result.optimizedBytes,
            optimizedPages: result.optimizedPages,
            pageCount: result.pageCount,
            validation: result.validation,
            diagnostics: result.diagnostics,
            previews: new AbortController(),
            previewTail: Promise.resolve(),
            saving: false,
            readers: 0,
            dropped: false,
        };
        // A cancel, close, or document teardown that arrived before registration still wins.
        signal.throwIfAborted();
        if (!isDocumentStillOpenWithRef(path, senderId, entry.ref)) {
            return notReadyResult('cancelled', options.preset);
        }
        // One candidate per window and document: a new one replaces the last.
        const replaced = [...candidates.values()].filter((other) => other.senderId === senderId && other.documentRef === entry.ref);
        candidates.set(candidate.candidateId, candidate);
        stored = true;
        await Promise.all(replaced.map(dropCandidate));
        if (
            signal.aborted ||
            candidate.dropped ||
            candidates.get(candidate.candidateId) !== candidate ||
            !isDocumentStillOpenWithRef(path, senderId, entry.ref)
        ) {
            await dropCandidate(candidate);
            return notReadyResult('cancelled', options.preset);
        }
        return {
            outcome: 'ready',
            candidateId: candidate.candidateId,
            validation: candidate.validation,
            ...candidateSizes(candidate),
        };
    } catch (error) {
        if (signal.aborted) {
            if (!isAbortError(error)) {
                logger.debug('Optimize run failed after it was canceled', { requestId, error: getErrorMessage(error) });
            }
            return notReadyResult('cancelled', options.preset);
        }
        throw error;
    } finally {
        if (activeRuns.get(key) === run) {
            activeRuns.delete(key);
        }
        if (!stored) {
            if (stagedDir !== null) {
                await removeStagedDir(stagedDir);
            }
            if (pinnedRef !== null) {
                await releasePin(pinnedRef, senderId);
            }
        }
    }
}

/** Ends the window's `prepareOptimizedPdfCandidate` run started with `requestId`. */
export function cancelPdfOptimize(context: Pick<IDocumentsWebContentsContext, 'senderId'>, requestId: string) {
    const run = activeRuns.get(runKey(context.senderId, requestId));
    if (!run || run.senderId !== context.senderId) {
        return Promise.resolve({ canceled: false });
    }
    run.controller.abort();
    return Promise.resolve({ canceled: true });
}

/** Removes the window's candidate; false when it is gone or another window's. */
export async function discardOptimizedPdfCandidate(context: Pick<IDocumentsWebContentsContext, 'senderId'>, candidateId: string) {
    const candidate = findOwnedCandidate(candidateId, context.senderId);
    if (!candidate) {
        return false;
    }
    await dropCandidate(candidate);
    return true;
}

const OPTIMIZE_OVERWRITE_ORIGINAL_ERROR = 'Cannot overwrite the original PDF with an optimized copy; choose a different file location.';

async function assertOptimizeTargetNotOriginal(entry: ReturnType<typeof requireOpenDocument>, targetPath: string) {
    const destination = entry.doc.state().destination;
    const identity =
        getProtectedSignedOriginal(entry) ??
        (destination ? await captureProtectedSignedOriginalIdentity(destination, entry.admission) : null);
    if (identity && (await isSameProtectedSignedOriginalPath(targetPath, identity))) {
        throw new Error(OPTIMIZE_OVERWRITE_ORIGINAL_ERROR);
    }
}

/**
 * Saves the window's candidate as a copy the reader picks in a Save dialog,
 * while the document is still at the revision the candidate was made from.
 * Closing the dialog keeps the candidate for another try.
 */
export async function saveOptimizedPdfCandidate(
    context: IDocumentsDialogContext,
    workingPath: string,
    candidateId: string,
    revisionOptions?: IDocumentMutationRevisionOptions,
): Promise<IPdfOptimizeResult> {
    const path = requireWorkingPath(workingPath);
    const expected = normalizeExpectedDocumentRevisionToken(revisionOptions);
    const candidate = findOwnedCandidate(candidateId, context.senderId);
    const entry = await requireManagedWorkingCopy(path, context.senderId);
    if (!candidate || candidate.documentRef !== entry.ref) {
        throw new Error('The optimized copy is gone; optimize the document again');
    }
    if (candidate.saving) {
        throw new Error('The optimized copy is already being saved');
    }
    candidate.saving = true;
    try {
        await assertCandidateRevisionCurrent(candidate, path, expected);
        const targetPath = await showSaveDialogWithExtension(context, {
            title: te('dialogs.saveOptimizedPdfAs'),
            defaultPath: getSuggestedOptimizeName(path, context.senderId),
            filterName: te('dialogs.pdfFiles'),
            extension: 'pdf',
        });
        if (!targetPath) {
            return {
                outcome: 'cancelled',
                path: null,
                validation: null,
                ...candidateSizes(candidate),
            };
        }
        if (isReservedTempPath(targetPath)) {
            throw new Error('Invalid file path: cannot save into reserved application directory');
        }
        await assertOptimizeTargetNotOriginal(entry, targetPath);
        // The dialog may have been open while the document or the candidate changed.
        if (candidates.get(candidate.candidateId) !== candidate) {
            throw new Error('The optimized copy is gone; optimize the document again');
        }
        await assertCandidateRevisionCurrent(candidate, path, expected);
        const savedPath = await readCandidate(candidate, async () => {
            // A copy beside the target first, so the rename that publishes it never crosses volumes.
            const siblingPath = makeSiblingTempPath(targetPath);
            try {
                await copyFile(candidate.stagedPath, siblingPath, constants.COPYFILE_EXCL);
                await atomicReplace(siblingPath, targetPath, {
                    assertDestinationCurrent: () => assertDestinationWritable(targetPath),
                });
            } finally {
                await rm(siblingPath, { force: true }).catch(() => undefined);
            }
            return requireDocumentRef(targetPath);
        });
        const result: IPdfOptimizeResult = {
            outcome: 'saved',
            path: savedPath,
            validation: candidate.validation,
            ...candidateSizes(candidate),
        };
        await dropCandidate(candidate);
        allowOpenPath(savedPath, context.sender);
        allowExportPath(savedPath, context.sender);
        try {
            await addRecentFile(savedPath);
            updateRecentFilesMenu();
        } catch (recentError) {
            logger.warn('Failed to update recent files after saving optimized PDF copy', {
                savedPath,
                error: getErrorMessage(recentError),
            });
        }
        context.parentWindow?.setRepresentedFilename(savedPath);
        return result;
    } finally {
        candidate.saving = false;
    }
}

interface IPreviewBox {
    xPoints: number;
    yPoints: number;
    widthPoints: number;
    heightPoints: number;
}

interface IPreviewGeometry {
    box: IPreviewBox;
    rotation: TPdfPageQuarterRotation;
    userUnit: number;
}

interface IPreviewRaster {
    width: number;
    height: number;
    png: Uint8Array;
}

function isSkippablePreviewEngineError(error: unknown) {
    return hasNativeErrorCode(error) && PREVIEW_SKIPPABLE_ENGINE_CODES.has(error.code);
}

function pngChunk(type: string, data: Uint8Array) {
    const chunk = Buffer.alloc(12 + data.byteLength);
    chunk.writeUInt32BE(data.byteLength, 0);
    chunk.write(type, 4, 'ascii');
    chunk.set(data, 8);
    chunk.writeUInt32BE(crc32(chunk.subarray(4, 8 + data.byteLength)), 8 + data.byteLength);
    return chunk;
}

/** Streams a raw opaque RGBA8 tile through Node's zlib thread pool into an 8-bit RGB PNG. */
async function encodeRgbPngFromRgbaFile(
    rgbaPath: string,
    width: number,
    height: number,
    options: { deflateLevel: number; signal?: AbortSignal },
): Promise<Uint8Array> {
    const expectedBytes = width * height * 4;
    const handle = await open(rgbaPath, 'r');
    try {
        const fileStats = await handle.stat();
        if (fileStats.size !== expectedBytes) {
            throw new Error(`Optimize preview tile size ${String(fileStats.size)} does not match ${String(width)}x${String(height)} RGBA8`);
        }
        const rgbaRowBytes = width * 4;
        const rgbRowBytes = width * 3;
        const rowsPerBlock = Math.max(1, Math.floor(PNG_ENCODE_BLOCK_BYTES / rgbaRowBytes));
        const header = Buffer.alloc(13);
        header.writeUInt32BE(width, 0);
        header.writeUInt32BE(height, 4);
        header[8] = 8;
        header[9] = 2;
        const chunks: Buffer[] = [PNG_SIGNATURE, pngChunk('IHDR', header)];
        let totalBytes = chunks[0]!.byteLength + chunks[1]!.byteLength;
        await pipeline(
            async function* scanlines() {
                for (let row = 0; row < height; row += rowsPerBlock) {
                    options.signal?.throwIfAborted();
                    const rows = Math.min(rowsPerBlock, height - row);
                    const rgba = Buffer.allocUnsafe(rows * rgbaRowBytes);
                    let readOffset = 0;
                    while (readOffset < rgba.byteLength) {
                        const { bytesRead } = await handle.read(
                            rgba,
                            readOffset,
                            rgba.byteLength - readOffset,
                            row * rgbaRowBytes + readOffset,
                        );
                        if (bytesRead === 0) {
                            throw new Error('Truncated Optimize preview RGBA8 tile');
                        }
                        readOffset += bytesRead;
                    }
                    // Every PNG scanline starts with its filter type; 0 stores the RGB row as is.
                    const block = Buffer.alloc(rows * (rgbRowBytes + 1));
                    for (let rowIndex = 0; rowIndex < rows; rowIndex += 1) {
                        const srcRow = rowIndex * rgbaRowBytes;
                        const dstRow = rowIndex * (rgbRowBytes + 1) + 1;
                        for (let x = 0; x < width; x += 1) {
                            const src = srcRow + x * 4;
                            const dst = dstRow + x * 3;
                            block[dst] = rgba[src]!;
                            block[dst + 1] = rgba[src + 1]!;
                            block[dst + 2] = rgba[src + 2]!;
                        }
                    }
                    yield block;
                }
            },
            createDeflate({
                level: options.deflateLevel,
                chunkSize: PNG_ENCODE_BLOCK_BYTES,
            }),
            async (compressed: AsyncIterable<Buffer>) => {
                for await (const chunk of compressed) {
                    const idat = pngChunk('IDAT', chunk);
                    chunks.push(idat);
                    totalBytes += idat.byteLength;
                }
            },
        );
        const iend = pngChunk('IEND', new Uint8Array());
        chunks.push(iend);
        totalBytes += iend.byteLength;
        return Buffer.concat(chunks, totalBytes);
    } finally {
        await handle.close();
    }
}

async function withPreviewTimeout<T>(signal: AbortSignal, run: (renderSignal: AbortSignal) => Promise<T>): Promise<T> {
    signal.throwIfAborted();
    const controller = new AbortController();
    const onAbort = () => controller.abort(signal.reason);
    signal.addEventListener('abort', onAbort, { once: true });
    const timer = setTimeout(() => {
        controller.abort(new DOMException('Optimize preview render timed out', 'TimeoutError'));
    }, PREVIEW_RENDER_TIMEOUT_MS);
    try {
        return await run(controller.signal);
    } finally {
        clearTimeout(timer);
        signal.removeEventListener('abort', onAbort);
    }
}

/** The DPI that keeps the page's longer side within `maxDimensionPx`, never above `PREVIEW_MAX_DPI`. */
export function resolvePreviewDpi(geometry: IPreviewGeometry, maxDimensionPx: number) {
    const swaps = geometry.rotation === 90 || geometry.rotation === 270;
    const widthPoints = (swaps ? geometry.box.heightPoints : geometry.box.widthPoints) * geometry.userUnit;
    const heightPoints = (swaps ? geometry.box.widthPoints : geometry.box.heightPoints) * geometry.userUnit;
    let dpi = Math.min(PREVIEW_MAX_DPI, (maxDimensionPx * 72) / Math.max(widthPoints, heightPoints));
    // Rounding up a pixel must not cross the bound.
    for (let attempt = 0; attempt < 4; attempt += 1) {
        const { widthPx, heightPx } = resolvePdfRasterDimensions(
            {
                widthPoints: geometry.box.widthPoints,
                heightPoints: geometry.box.heightPoints,
                rotation: geometry.rotation,
                userUnit: geometry.userUnit,
            },
            dpi,
        );
        const longest = Math.max(widthPx, heightPx);
        if (longest <= maxDimensionPx) {
            return dpi;
        }
        dpi *= (maxDimensionPx - 1) / longest;
    }
    return dpi;
}

async function renderPreviewRaster(
    sourcePath: string,
    pageNumber: number,
    geometry: IPreviewGeometry,
    dpi: number,
    scratchRoot: string,
    signal: AbortSignal,
): Promise<IPreviewRaster> {
    const { widthPx, heightPx } = resolvePdfRasterDimensions(
        {
            widthPoints: geometry.box.widthPoints,
            heightPoints: geometry.box.heightPoints,
            rotation: geometry.rotation,
            userUnit: geometry.userUnit,
        },
        dpi,
    );
    if (widthPx < 1 || heightPx < 1 || widthPx > PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION || heightPx > PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION) {
        throw Object.assign(new Error(`Optimize preview dimensions ${String(widthPx)}x${String(heightPx)} exceed preview bounds`), {
            code: 'too-large',
        });
    }
    const { box, rotation, userUnit } = geometry;
    const viewport = createPdfPageViewport({
        viewBox: [box.xPoints, box.yPoints, box.xPoints + box.widthPoints, box.yPoints + box.heightPoints],
        userUnit,
        scale: dpi / 72,
        rotation,
    });
    const outputPath = join(scratchRoot, `tile-${randomUUID()}.rgba`);
    let writtenPath: string | null = null;
    try {
        const { output } = await withPreviewTimeout(signal, (renderSignal) =>
            runDesktopEngine(
                {
                    kind: 'pdf-operation',
                    options: {
                        operation: RENDER_PAGE_TILE_OPERATION,
                        pages: [pageNumber],
                        payload: {
                            width: widthPx,
                            height: heightPx,
                            matrix: viewport.transform,
                            opaque: true,
                            slice: {
                                intent: 'none',
                            },
                        },
                    },
                },
                [sourcePath],
                { outputPath, signal: renderSignal },
            ),
        );
        writtenPath = output;
        if (output === null) {
            throw new Error('Optimize preview rendered no tile');
        }
        const png = await encodeRgbPngFromRgbaFile(output, widthPx, heightPx, {
            deflateLevel: PREVIEW_PNG_DEFLATE_LEVEL,
            signal,
        });
        return { width: widthPx, height: heightPx, png };
    } finally {
        await rm(outputPath, { force: true }).catch(() => undefined);
        if (writtenPath !== null && writtenPath !== outputPath) {
            await rm(writtenPath, { force: true }).catch(() => undefined);
        }
    }
}

async function probePreviewGeometry(sourcePath: string, pageNumber: number, signal: AbortSignal): Promise<IPreviewGeometry | null> {
    if (!Number.isSafeInteger(pageNumber) || pageNumber < 1) {
        return null;
    }
    const { report } = await withPreviewTimeout(signal, (renderSignal) =>
        runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'getPageGeometry',
                    pages: [pageNumber],
                },
            },
            [sourcePath],
            { signal: renderSignal },
        ),
    );
    const geometry = decodePageGeometry(report.data);
    if (geometry === null) {
        return null;
    }
    const view = geometry.cropBox ?? geometry.mediaBox;
    const box = {
        xPoints: view.x,
        yPoints: view.y,
        widthPoints: view.width,
        heightPoints: view.height,
    };
    const finite = [box.xPoints, box.yPoints, box.widthPoints, box.heightPoints, geometry.userUnit, geometry.rotation].every(
        Number.isFinite,
    );
    if (!finite || box.widthPoints <= 0 || box.heightPoints <= 0 || geometry.userUnit <= 0) {
        return null;
    }
    return {
        box,
        rotation: normalizePdfPageRotation(geometry.rotation),
        userUnit: geometry.userUnit,
    };
}

/** Both pages rendered at most `maxDimensionPx` on a side, the candidate in the document page's own viewport. */
async function renderPreviewPairAt(
    sourcePath: string,
    candidatePath: string,
    pageNumber: number,
    maxDimensionPx: number,
    scratchRoot: string,
    signal: AbortSignal,
): Promise<{ original: IPreviewRaster; optimized: IPreviewRaster } | null> {
    const geometry = await probePreviewGeometry(sourcePath, pageNumber, signal);
    if (geometry === null) {
        return null;
    }
    const dpi = resolvePreviewDpi(geometry, maxDimensionPx);
    const original = await renderPreviewRaster(sourcePath, pageNumber, geometry, dpi, scratchRoot, signal);
    const optimized = await renderPreviewRaster(candidatePath, pageNumber, geometry, dpi, scratchRoot, signal);
    if (optimized.width !== original.width || optimized.height !== original.height) {
        throw new Error('Optimize preview pages rendered at different sizes');
    }
    return { original, optimized };
}

function previewBytes(pair: { original: IPreviewRaster; optimized: IPreviewRaster }) {
    return pair.original.png.byteLength + pair.optimized.png.byteLength;
}

/**
 * One page of the candidate's source revision and of the candidate, rendered
 * the same way without annotations. Null when the candidate or page is gone,
 * or when even a smaller render would not fit the response cap.
 */
export async function renderOptimizedPdfPreviewPair(
    context: Pick<IDocumentsWebContentsContext, 'senderId'>,
    workingPath: string,
    candidateId: string,
    pageNumber: number,
): Promise<IPdfOptimizePreviewPair | null> {
    const path = requireWorkingPath(workingPath);
    const candidate = findOwnedCandidate(candidateId, context.senderId);
    if (!candidate || !Number.isSafeInteger(pageNumber) || pageNumber < 1 || pageNumber > candidate.pageCount) {
        return null;
    }
    const entry = await requireManagedWorkingCopy(path, context.senderId).catch(() => null);
    if (entry?.ref !== candidate.documentRef) {
        return null;
    }
    // One preview at a time per candidate.
    const render = candidate.previewTail.then(() => renderCandidatePreview(candidate, pageNumber));
    candidate.previewTail = render.catch(() => undefined);
    return render;
}

async function renderCandidatePreview(candidate: IStagedOptimizeCandidate, pageNumber: number): Promise<IPdfOptimizePreviewPair | null> {
    const signal = candidate.previews.signal;
    if (candidate.dropped || signal.aborted) {
        return null;
    }
    try {
        return await readCandidate(candidate, () =>
            runWithWorkingCopyReadBacking(
                candidate.pinnedRef,
                (sourcePath) =>
                    usingManagedScratchScope('pdfExport-scope-', getAppTempDir(), async (scratchRoot) => {
                        let maxDimension = PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION;
                        let pair = await renderPreviewPairAt(
                            sourcePath,
                            candidate.stagedPath,
                            pageNumber,
                            maxDimension,
                            scratchRoot,
                            signal,
                        );
                        if (pair !== null && previewBytes(pair) > PDF_OPTIMIZE_PREVIEW_MAX_BYTES) {
                            // PNG bytes scale with pixels: one smaller render, with a margin.
                            maxDimension = Math.max(
                                1,
                                Math.floor(maxDimension * Math.sqrt(PDF_OPTIMIZE_PREVIEW_MAX_BYTES / previewBytes(pair)) * 0.9),
                            );
                            pair = await renderPreviewPairAt(
                                sourcePath,
                                candidate.stagedPath,
                                pageNumber,
                                maxDimension,
                                scratchRoot,
                                signal,
                            );
                        }
                        if (pair === null || previewBytes(pair) > PDF_OPTIMIZE_PREVIEW_MAX_BYTES) {
                            return null;
                        }
                        return {
                            pageNumber,
                            width: pair.original.width,
                            height: pair.original.height,
                            originalPng: pair.original.png,
                            optimizedPng: pair.optimized.png,
                        };
                    }),
                { ownerWebContentsId: candidate.senderId },
            ),
        );
    } catch (error) {
        if (signal.aborted || candidate.dropped) {
            return null;
        }
        if (hasNativeErrorCode(error) && PREVIEW_SKIPPABLE_ENGINE_CODES.has(error.code)) {
            logger.debug('Optimize preview page refused by the document engine', { pageNumber, code: error.code });
            return null;
        }
        throw error;
    }
}

/** Renders one pinned source page, releasing the pin only after the engine finishes. */
export async function capturePdfOptimizeDraftSample(
    { senderId }: Pick<IDocumentsWebContentsContext, 'senderId'>,
    workingPath: string,
    pageNumber: number,
    requestId: TRequestId,
    revisionToken: TDocumentRevisionToken,
): Promise<IPdfOptimizeDraftSample | null> {
    const path = requireWorkingPath(workingPath);
    const { ref: documentRef } = requireOpenDocument(path, senderId);
    const key = runKey(senderId, requestId);
    if (draftCaptures.has(key)) {
        return null;
    }
    const controller = new AbortController();
    const { signal } = controller;
    draftCaptures.set(key, { senderId, documentRef, controller });
    try {
        const pinnedRef = await pinOpenDocumentRevision(path, revisionToken, senderId);
        const sample = await runWithWorkingCopyReadBacking(
            pinnedRef,
            (sourcePath) => {
                signal.throwIfAborted();
                return usingManagedScratchScope('pdfExport-scope-', getAppTempDir(), async (scratchRoot) => {
                    const geometry = await probePreviewGeometry(sourcePath, pageNumber, signal);
                    if (geometry === null) {
                        return null;
                    }
                    const dpi = resolvePreviewDpi(geometry, PDF_OPTIMIZE_DRAFT_MAX_DIMENSION);
                    const raster = await renderPreviewRaster(sourcePath, pageNumber, geometry, dpi, scratchRoot, signal);
                    return { ...raster, pageNumber, dpi };
                });
            },
            { ownerWebContentsId: senderId },
        ).finally(() => releasePin(pinnedRef, senderId));
        signal.throwIfAborted();
        await assertWorkingCopyRevisionCurrent(path, revisionToken, senderId);
        return signal.aborted ||
            !sample ||
            Math.max(sample.width, sample.height) > PDF_OPTIMIZE_DRAFT_MAX_DIMENSION ||
            sample.png.byteLength > PDF_OPTIMIZE_PREVIEW_MAX_BYTES
            ? null
            : sample;
    } catch (error) {
        if (signal.aborted || isSkippablePreviewEngineError(error)) {
            return null;
        }
        if (error instanceof WorkingCopyMaterializationError && error.code === 'SOURCE_BACKING_CHANGED') {
            throw createStaleRevisionError({ expectedRevision: revisionToken, message: error.message });
        }
        throw error;
    } finally {
        draftCaptures.delete(key);
    }
}

export function cancelPdfOptimizeDraftSample(context: Pick<IDocumentsWebContentsContext, 'senderId'>, requestId: TRequestId) {
    const capture = draftCaptures.get(runKey(context.senderId, requestId));
    capture?.controller.abort();
    return { canceled: capture !== undefined };
}

/** Removes the window's candidates and aborts active Optimize runs for a document it closed. */
export async function discardOptimizedPdfCandidatesForDocument(senderId: number, workingPath: string) {
    let documentRef: string;
    try {
        documentRef = requireOpenDocument(workingPath, senderId).ref;
    } catch {
        documentRef = workingPath;
    }
    for (const capture of draftCaptures.values()) {
        if (capture.senderId === senderId && capture.documentRef === documentRef) {
            capture.controller.abort();
        }
    }
    for (const run of activeRuns.values()) {
        if (run.senderId === senderId && (run.documentRef === documentRef || run.documentRef === workingPath)) {
            run.controller.abort();
        }
    }
    await Promise.all(
        [...candidates.values()]
            .filter((candidate) => candidate.senderId === senderId && candidate.documentRef === documentRef)
            .map(dropCandidate),
    );
}

/** Ends a window's Optimize runs and removes its candidates: it closed, crashed or navigated away. */
export async function releaseOptimizePdfStateForSender(senderId: number) {
    for (const capture of draftCaptures.values()) {
        if (capture.senderId === senderId) {
            capture.controller.abort();
        }
    }
    for (const run of activeRuns.values()) {
        if (run.senderId === senderId) {
            run.controller.abort();
        }
    }
    await Promise.all([...candidates.values()].filter((candidate) => candidate.senderId === senderId).map(dropCandidate));
}

/** What a test can observe of the store without reading files. */
export function getOptimizePdfCandidateStateForTests() {
    return {
        candidates: [...candidates.values()].map((candidate) => ({
            candidateId: candidate.candidateId,
            senderId: candidate.senderId,
            documentRef: candidate.documentRef,
            stagedPath: candidate.stagedPath,
            pinnedRef: candidate.pinnedRef,
            revisionToken: candidate.revisionToken,
        })),
        activeRuns: [...activeRuns.keys()],
    };
}
