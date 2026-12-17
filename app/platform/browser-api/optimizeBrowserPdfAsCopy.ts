import type {
    IDocumentMutationRevisionOptions,
    IPdfOptimizeCandidateResult,
    IPdfOptimizeDiagnostics,
    IPdfOptimizeDraftSample,
    IPdfOptimizeInspection,
    IPdfOptimizeOptions,
    IPdfOptimizePreviewPair,
    IPdfOptimizeResult,
} from '@contracts/electronApiDocuments';
import {
    PDF_OPTIMIZE_DRAFT_MAX_DIMENSION,
    PDF_OPTIMIZE_PREVIEW_MAX_BYTES,
    PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION,
} from '@contracts/electronApiDocuments';
import type { IPdfValidationResult } from '@contracts/pdfConformance';
import type { TDocumentRef } from '@contracts/documentRef';
import { createRequestId, type TRequestId } from '@contracts/shared';
import type { IPdfDocument, IPdfPage } from '@app/types/pdfDocument';
import { isAbortError } from '@contracts/isAbortError';
import { getPdfOptimizeRefusalReason } from '@pdf-core/pdfConformanceHelpers';
import { optimizeProgress, optimizeValidation, PDF_OPTIMIZE_PASS_TIMEOUT_MS } from '@pdf-core/pdfOptimization';
import { runBrowserEngine } from './runBrowserEngine';
import { browserDocumentStore, getBrowserDocumentFileName } from '@app/platform/browserDocumentStore';
import { createBrowserStoreStagedArtifact } from '@app/platform/browser/browserStagedArtifact';
import { analyzeBrowserPdfConformance } from '@app/platform/browser-api/browserPdfValidation';
import { savePdfAsFromWorkingCopy, type IBrowserFinalizedPublication } from '@app/platform/browser-api/browserSaveTargets';
import { BrowserFileWriteOutcomeError, pickSaveTarget } from '@app/platform/browser-api/browserFilePickerAdapter';
import { BrowserOcrRasterTooLargeError } from '@app/platform/browser-api/browserOcrRaster';
import { streamBrowserPdfRasterTiles } from '@app/platform/browser-api/browserPdfRaster';
import { inspectPdfOptimize, sha256PdfSourceFile } from '@app/platform/browser-api/browserPageOpsCore';
import { loadBrowserPdfDocument } from '@app/platform/browser-api/loadBrowserPdfDocument';
import { buildPdfSaveTypes } from '@app/platform/browser-api/browserFileAccepts';
import { ensurePdfExtension, getOptimizedPdfName } from '@app/platform/browser-api/browserFileName';
import { emitBrowserPdfOptimizeProgress } from '@app/platform/browser-api/documentsMenuCapability';

type TRevisionToken = NonNullable<IDocumentMutationRevisionOptions['expectedDocumentRevisionToken']>;
type TPickedSaveTarget = IBrowserFinalizedPublication['target'];

interface IOptimizeRun {
    requestId: TRequestId;
    preset: IPdfOptimizeOptions['preset'];
    signal: AbortSignal;
    fileName: string;
}

/** What one optimization of a working copy's pinned revision produced. */
interface IOptimizedWorkingCopy {
    outcome: 'ready' | 'not-smaller' | 'invalid';
    revision: TRevisionToken;
    sourceRef: string;
    /** The candidate's transient store document, the caller's to keep or remove; null unless `ready`. */
    stagedRef: TDocumentRef | null;
    validation: IPdfValidationResult | null;
    sizes: {
        preset: IPdfOptimizeOptions['preset'];
        originalBytes: number;
        optimizedBytes: number;
        optimizedPages: number;
        pageCount: number;
        diagnostics: IPdfOptimizeDiagnostics;
    };
}

/** A ready candidate, kept in the store until it is saved or discarded. */
interface IStagedCandidate {
    id: string;
    path: TDocumentRef;
    revision: TRevisionToken;
    sourceRef: string;
    stagedRef: TDocumentRef;
    sha256: string;
    validation: IPdfValidationResult;
    sizes: IOptimizedWorkingCopy['sizes'];
    saving: boolean;
    /** Ends a preview being rendered when the candidate goes. */
    previews: AbortController;
}

/** A preview pair over the byte cap is rendered again this much smaller, a few times at most. */
const PREVIEW_SHRINK_FACTOR = 0.75;
const PREVIEW_MAX_ATTEMPTS = 4;
const TRANSIENT_PDF_OUTPUT = {
    mimeType: 'application/pdf',
    saveKind: 'pdf',
    kind: 'output',
    retention: 'transient',
} as const;

const stagedCandidates = new Map<string, IStagedCandidate>();
const stagedCandidateIdByPath = new Map<TDocumentRef, string>();
const activeRuns = new Map<TRequestId, AbortController>();

/** The revision a caller expects, when it named one; otherwise the current revision is pinned. */
function expectedRevision(revisionOptions: IDocumentMutationRevisionOptions | undefined) {
    const token = revisionOptions?.expectedDocumentRevisionToken;
    return token ? { token } : undefined;
}

async function optimizeWorkingCopy(
    path: TDocumentRef,
    options: IPdfOptimizeOptions,
    revisionOptions: IDocumentMutationRevisionOptions | undefined,
    run: IOptimizeRun,
): Promise<IOptimizedWorkingCopy> {
    const { blob, token } = await browserDocumentStore.readableRevision(path, expectedRevision(revisionOptions));
    const revision = token as TRevisionToken;
    const sourceRef = await browserDocumentStore.getSourceRef(path);
    const { report, output } = await runBrowserEngine<'optimize'>({ kind: 'optimize', options }, [blob], {
        signal: run.signal,
        onProgress: optimizeProgress(run, emitBrowserPdfOptimizeProgress),
    });
    run.signal.throwIfAborted();
    await browserDocumentStore.assertDocumentRevisionCurrent(path, revision);
    const { outcome, validationError, warnings, ...sizes } = report;
    const validation = outcome === 'not-smaller' ? null : optimizeValidation(validationError, warnings);
    let stagedRef: TDocumentRef | null = null;
    if (outcome === 'ready') {
        if (!output) {
            throw new Error('Optimize did not return its candidate');
        }
        stagedRef = await browserDocumentStore.createStoredDocument(run.fileName, output, {
            ...TRANSIENT_PDF_OUTPUT,
            memoryFallback: !(await browserDocumentStore.keepsFiles()),
        });
    }
    return { outcome, revision, sourceRef, stagedRef, validation, sizes };
}

/** The SHA-256 of a staged candidate, read by range in a worker. */
async function sha256OfStaged(stagedRef: TDocumentRef, signal: AbortSignal) {
    return (await sha256PdfSourceFile(await browserDocumentStore.readableBlob(stagedRef), { signal })).sha256;
}

async function publishStaged(
    path: TDocumentRef,
    staged: { stagedRef: TDocumentRef; sha256: string; validation: IPdfValidationResult },
    revision: TRevisionToken,
    publication: IBrowserFinalizedPublication,
) {
    const stagedOutput = await createBrowserStoreStagedArtifact(browserDocumentStore, staged.stagedRef, {
        leaseId: crypto.randomUUID(),
        sha256: staged.sha256,
        validations: {
            structureCheck: true,
            structureResult: staged.validation,
            tailCheck: false,
            semanticCheck: false,
            fsynced: false,
        },
    });
    return savePdfAsFromWorkingCopy(
        path,
        { stagedOutput, forbidOverwriteOriginal: true },
        { expectedDocumentRevisionToken: revision },
        publication,
    );
}

function cancelledResult(preset: IPdfOptimizeOptions['preset']) {
    return {
        outcome: 'cancelled' as const,
        path: null,
        validation: null,
        preset,
        originalBytes: null,
        optimizedBytes: null,
        optimizedPages: null,
        pageCount: null,
    };
}

/**
 * Desktop's Optimize PDF in the browser, published to a target picked during
 * the request's user gesture. It optimizes the working copy's bytes as they
 * were when it started and publishes only a valid, strictly smaller result.
 * The signal cancels every phase until the external write commits.
 */
export async function optimizeBrowserPdfAsCopy(
    path: TDocumentRef,
    options: IPdfOptimizeOptions,
    requestId: TRequestId | undefined,
    revisionOptions: IDocumentMutationRevisionOptions | undefined,
    {
        target,
        signal = new AbortController().signal,
    }: {
        target: TPickedSaveTarget;
        signal?: AbortSignal;
    },
): Promise<IPdfOptimizeResult> {
    if (target.canceled) {
        return cancelledResult(options.preset);
    }
    const run: IOptimizeRun = {
        requestId: requestId ?? createRequestId('pdf-optimize'),
        preset: options.preset,
        signal,
        fileName: ensurePdfExtension(target.fileName),
    };
    const optimized = await optimizeWorkingCopy(path, options, revisionOptions, run);
    if (optimized.outcome !== 'ready') {
        return {
            ...optimized.sizes,
            outcome: optimized.outcome,
            path: null,
            validation: optimized.validation,
            ...(optimized.outcome === 'invalid' ? { optimizedBytes: null } : {}),
        };
    }
    const stagedRef = optimized.stagedRef!;
    try {
        const savedRef = await publishStaged(
            path,
            { stagedRef, sha256: await sha256OfStaged(stagedRef, signal), validation: optimized.validation! },
            optimized.revision,
            {
                kind: 'finalized',
                target,
                sourceRef: optimized.sourceRef,
                signal,
            },
        );
        return {
            ...optimized.sizes,
            outcome: savedRef ? 'saved' : 'cancelled',
            path: savedRef,
            validation: optimized.validation,
            optimizedBytes: savedRef ? optimized.sizes.optimizedBytes : null,
        };
    } finally {
        await browserDocumentStore.remove(stagedRef).catch(() => undefined);
    }
}

async function removeStagedCandidate(candidate: IStagedCandidate) {
    candidate.previews.abort();
    stagedCandidates.delete(candidate.id);
    if (stagedCandidateIdByPath.get(candidate.path) === candidate.id) {
        stagedCandidateIdByPath.delete(candidate.path);
    }
    await browserDocumentStore.remove(candidate.stagedRef).catch(() => undefined);
}

async function discardCandidateForPath(path: TDocumentRef) {
    const id = stagedCandidateIdByPath.get(path);
    const candidate = id === undefined ? undefined : stagedCandidates.get(id);
    if (candidate && !candidate.saving) {
        await removeStagedCandidate(candidate);
    }
}

/**
 * Optimizes the working copy's current revision into a staged candidate and
 * writes nothing the reader sees. A path keeps one candidate: preparing
 * another discards the last. `cancelBrowserPdfOptimize(requestId)` ends the
 * run, in its worker, and it resolves `cancelled`.
 */
export async function prepareBrowserOptimizedPdfCandidate(
    path: TDocumentRef,
    options: IPdfOptimizeOptions,
    requestId?: TRequestId,
    revisionOptions?: IDocumentMutationRevisionOptions,
): Promise<IPdfOptimizeCandidateResult> {
    const id = requestId ?? createRequestId('pdf-optimize');
    activeRuns.get(id)?.abort();
    const controller = new AbortController();
    activeRuns.set(id, controller);
    const run: IOptimizeRun = {
        requestId: id,
        preset: options.preset,
        signal: controller.signal,
        fileName: ensurePdfExtension(getOptimizedPdfName(getBrowserDocumentFileName(path))),
    };
    try {
        await discardCandidateForPath(path);
        const optimized = await optimizeWorkingCopy(path, options, revisionOptions, run);
        if (optimized.outcome !== 'ready') {
            return {
                ...optimized.sizes,
                outcome: optimized.outcome,
                validation: optimized.validation,
            };
        }
        const stagedRef = optimized.stagedRef!;
        let registered = false;
        try {
            const sha256 = await sha256OfStaged(stagedRef, controller.signal);
            controller.signal.throwIfAborted();
            const candidate: IStagedCandidate = {
                id: crypto.randomUUID(),
                path,
                revision: optimized.revision,
                sourceRef: optimized.sourceRef,
                stagedRef,
                sha256,
                validation: optimized.validation!,
                sizes: optimized.sizes,
                saving: false,
                previews: new AbortController(),
            };
            // A run for the same path that finished meanwhile is superseded by this one.
            // Loop until no other candidate is indexed on `path` when registration commits synchronously.
            while (true) {
                const existingId = stagedCandidateIdByPath.get(path);
                if (existingId === undefined) {
                    break;
                }
                const existing = stagedCandidates.get(existingId);
                if (!existing) {
                    stagedCandidateIdByPath.delete(path);
                    break;
                }
                if (existing.saving) {
                    throw new Error('The optimized copy is already being saved');
                }
                await discardCandidateForPath(path);
                if (controller.signal.aborted) {
                    controller.signal.throwIfAborted();
                }
            }
            stagedCandidates.set(candidate.id, candidate);
            stagedCandidateIdByPath.set(path, candidate.id);
            registered = true;
            return {
                ...candidate.sizes,
                outcome: 'ready',
                candidateId: candidate.id,
                validation: candidate.validation,
            };
        } finally {
            if (!registered) {
                await browserDocumentStore.remove(stagedRef).catch(() => undefined);
            }
        }
    } catch (error) {
        if (controller.signal.aborted || isAbortError(error)) {
            const { path: _path, ...cancelled } = cancelledResult(options.preset);
            return cancelled;
        }
        throw error;
    } finally {
        if (activeRuns.get(id) === controller) {
            activeRuns.delete(id);
        }
    }
}

/** Ends the run `prepareBrowserOptimizedPdfCandidate` started with `requestId`, in its worker. */
export function cancelBrowserPdfOptimize(requestId: TRequestId) {
    const controller = activeRuns.get(requestId);
    if (!controller) {
        return { canceled: false };
    }
    controller.abort(new DOMException('Optimize PDF was canceled', 'AbortError'));
    return { canceled: true };
}

/** Removes a staged candidate; false when it was already gone or is being saved. */
export async function discardBrowserOptimizedPdfCandidate(candidateId: string) {
    const candidate = stagedCandidates.get(candidateId);
    if (!candidate || candidate.saving) {
        return false;
    }
    await removeStagedCandidate(candidate);
    return true;
}

function requireCandidate(path: TDocumentRef, candidateId: string) {
    const candidate = stagedCandidates.get(candidateId);
    if (!candidate || candidate.path !== path) {
        throw new Error('The optimized copy is no longer available; optimize the document again.');
    }
    return candidate;
}

/**
 * Saves a ready candidate as a copy at `target`, or at a target picked now.
 * The document must still be at the candidate's revision, checked before the
 * picker's target is written and again at publication. A canceled picker keeps
 * the candidate; a save takes it.
 */
export async function saveBrowserOptimizedPdfCandidate(
    path: TDocumentRef,
    candidateId: string,
    revisionOptions?: IDocumentMutationRevisionOptions,
    target?: TPickedSaveTarget,
    signal: AbortSignal = new AbortController().signal,
): Promise<IPdfOptimizeResult> {
    const candidate = requireCandidate(path, candidateId);
    if (candidate.saving) {
        throw new Error('The optimized copy is already being saved.');
    }
    candidate.saving = true;
    try {
        const expected = revisionOptions?.expectedDocumentRevisionToken;
        if (expected !== undefined && expected !== null && expected !== candidate.revision) {
            throw new Error('The document changed after it was optimized; optimize it again.');
        }
        await browserDocumentStore.assertDocumentRevisionCurrent(path, candidate.revision);
        const picked =
            target ??
            (await pickSaveTarget({
                suggestedName: getOptimizedPdfName(getBrowserDocumentFileName(path)),
                pickerTypes: buildPdfSaveTypes(),
            }));
        if (picked.canceled) {
            return cancelledResult(candidate.sizes.preset);
        }
        let savedRef: TDocumentRef | null;
        try {
            savedRef = await publishStaged(path, candidate, candidate.revision, {
                kind: 'finalized',
                target: picked,
                sourceRef: candidate.sourceRef,
                signal,
            });
        } catch (error) {
            // A file that was written stays written; the candidate cannot be saved twice.
            if (error instanceof BrowserFileWriteOutcomeError && error.externalWriteCommitted) {
                candidate.saving = false;
                await removeStagedCandidate(candidate);
            }
            throw error;
        }
        if (!savedRef) {
            return cancelledResult(candidate.sizes.preset);
        }
        candidate.saving = false;
        await removeStagedCandidate(candidate);
        return {
            ...candidate.sizes,
            outcome: 'saved',
            path: savedRef,
            validation: candidate.validation,
        };
    } finally {
        candidate.saving = false;
    }
}

/**
 * Where the document's bytes are and what its images and pages are like, read
 * by range from its current revision: no copy of the whole document is made.
 * A PDF Optimize would not rewrite is refused as preparing it would be.
 */
export async function inspectBrowserPdfForOptimization(
    path: TDocumentRef,
    revisionOptions?: IDocumentMutationRevisionOptions,
): Promise<IPdfOptimizeInspection> {
    const { blob, token } = await browserDocumentStore.readableRevision(path, expectedRevision(revisionOptions));
    const conformance = await analyzeBrowserPdfConformance(path);
    const skipReason = getPdfOptimizeRefusalReason(conformance, { allowRemovePdfa: true });
    if (skipReason) {
        throw new Error(`Optimize PDF does not rewrite a ${skipReason}: it would no longer be one.`);
    }
    const { format: _format, ...report } = await inspectPdfOptimize(blob, { timeoutMs: PDF_OPTIMIZE_PASS_TIMEOUT_MS });
    await browserDocumentStore.assertDocumentRevisionCurrent(path, token);
    return {
        ...report,
        fileBytes: blob.size,
        pdfaLevel: conformance.pdfaLevel,
    };
}

function encodeCanvasPng(canvas: HTMLCanvasElement) {
    return new Promise<Uint8Array>((resolve, reject) => {
        canvas.toBlob((blob) => {
            if (!blob) {
                reject(new Error('Optimize preview PNG encoding failed'));
                return;
            }
            void blob.arrayBuffer().then((buffer) => resolve(new Uint8Array(buffer)), reject);
        }, 'image/png');
    });
}

/**
 * The page on white at exactly `width` × `height`, so a page a few points off
 * is cropped or padded with white, encoded by the browser from its canvas.
 * The preview's dimension cap is under the render tile edge: one tile holds it.
 */
async function renderPreviewPage(page: IPdfPage, scale: number, width: number, height: number, signal: AbortSignal) {
    const encoded: { png: Uint8Array | null } = { png: null };
    await streamBrowserPdfRasterTiles(page, page.getViewport({ scale }), signal, {
        annotations: 'exclude',
        // The exact pixel size, so a scale's rounding cannot ask for one pixel past the cap.
        region: { x: 0, y: 0, width, height },
        maxPixels: PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION * PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION,
        maxDimensionPx: PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION,
        tileSizePx: PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION,
        tooLarge: (tooWide, tooHigh) =>
            new BrowserOcrRasterTooLargeError(tooWide, tooHigh, PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION * PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION),
        onTile: async (_tile, canvas) => {
            encoded.png = await encodeCanvasPng(canvas);
        },
    });
    if (encoded.png === null) {
        throw new Error('Optimize preview rendered no page');
    }
    return encoded.png;
}

/** Captures a single page of the checked source without staging a PDF. */
export async function captureBrowserPdfOptimizeDraftSample(
    path: TDocumentRef,
    pageNumber: number,
    revisionToken: TRevisionToken,
    signal: AbortSignal,
): Promise<IPdfOptimizeDraftSample | null> {
    const { blob } = await browserDocumentStore.readableRevision(path, { token: revisionToken });
    const pdf = await loadBrowserPdfDocument(blob, { signal });
    let sample: IPdfOptimizeDraftSample;
    try {
        if (pageNumber > pdf.numPages) {
            return null;
        }
        const page = await pdf.getPage(pageNumber);
        try {
            const base = page.getViewport({ scale: 1 });
            const cap = PDF_OPTIMIZE_DRAFT_MAX_DIMENSION;
            const scale = Math.min(300 / 72, cap / Math.max(base.width, base.height, 1));
            const width = Math.max(1, Math.min(cap, Math.floor(base.width * scale)));
            const height = Math.max(1, Math.min(cap, Math.floor(base.height * scale)));
            const png = await renderPreviewPage(page, scale, width, height, signal);
            sample = { pageNumber, dpi: scale * 72, width, height, png };
        } finally {
            page.cleanup();
        }
    } finally {
        await pdf.loadingTask.destroy().catch(() => undefined);
    }
    signal.throwIfAborted();
    await browserDocumentStore.assertDocumentRevisionCurrent(path, revisionToken);
    return signal.aborted || sample.png.byteLength > PDF_OPTIMIZE_PREVIEW_MAX_BYTES ? null : sample;
}

/**
 * One page of the document's pinned revision and of a ready candidate,
 * rendered at one size without annotations, within the preview's dimension and
 * byte caps; null when the candidate, the page or a small enough render is
 * gone. Discarding the candidate ends the render.
 */
export async function renderBrowserOptimizedPdfPreviewPair(
    path: TDocumentRef,
    candidateId: string,
    pageNumber: number,
): Promise<IPdfOptimizePreviewPair | null> {
    const candidate = stagedCandidates.get(candidateId);
    if (!candidate || candidate.path !== path || !Number.isSafeInteger(pageNumber) || pageNumber < 1) {
        return null;
    }
    if (pageNumber > candidate.sizes.pageCount) {
        return null;
    }
    const signal = candidate.previews.signal;
    const { blob: sourceBlob } = await browserDocumentStore.readableRevision(path, { token: candidate.revision });
    const candidateBlob = await browserDocumentStore.readableBlob(candidate.stagedRef);
    const documents: IPdfDocument[] = [];
    try {
        const original = await loadBrowserPdfDocument(sourceBlob, { signal });
        documents.push(original);
        const optimized = await loadBrowserPdfDocument(candidateBlob, { signal });
        documents.push(optimized);
        if (pageNumber > original.numPages || pageNumber > optimized.numPages) {
            return null;
        }
        const originalPage = await original.getPage(pageNumber);
        const optimizedPage = await optimized.getPage(pageNumber);
        try {
            const base = originalPage.getViewport({ scale: 1 });
            const candidateBase = optimizedPage.getViewport({ scale: 1 });
            let scale = PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION / Math.max(base.width, base.height, 1);
            for (let attempt = 0; attempt < PREVIEW_MAX_ATTEMPTS; attempt += 1) {
                const width = Math.max(1, Math.min(PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION, Math.floor(base.width * scale)));
                const height = Math.max(1, Math.min(PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION, Math.floor(base.height * scale)));
                const candidateScale = Math.min(width / candidateBase.width, height / candidateBase.height);
                const originalPng = await renderPreviewPage(originalPage, scale, width, height, signal);
                const optimizedPng = await renderPreviewPage(optimizedPage, candidateScale, width, height, signal);
                if (originalPng.byteLength + optimizedPng.byteLength <= PDF_OPTIMIZE_PREVIEW_MAX_BYTES) {
                    return { pageNumber, width, height, originalPng, optimizedPng };
                }
                scale *= PREVIEW_SHRINK_FACTOR;
            }
            return null;
        } finally {
            originalPage.cleanup();
            optimizedPage.cleanup();
        }
    } finally {
        await Promise.all(documents.map((document) => document.loadingTask.destroy().catch(() => undefined)));
    }
}
