import * as v from 'valibot';
import { createPdfPageViewport } from 'evb-pdf-rs';
import { INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA } from '@contracts/browserPageOpsWriters';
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
} from '@contracts/electronApiDocuments';
import {
    PDF_OPTIMIZE_DRAFT_MAX_DIMENSION,
    PDF_OPTIMIZE_PREVIEW_MAX_BYTES,
    PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION,
} from '@contracts/electronApiDocuments';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import type { IPdfValidationResult } from '@contracts/pdfConformance';
import type { IPdfConformanceFactsWire } from '@contracts/pdfPageOpsWire.generated';
import type { TDocumentRef } from '@contracts/documentRef';
import { storeEngineResult, type IEngineHold } from '@contracts/engine';
import { isStaleRevisionError } from '@contracts/documentMutationErrors';
import { createRequestId, type TRequestId } from '@contracts/shared';
import { isAbortError } from '@contracts/isAbortError';
import { createPdfConformanceProfile, getPdfOptimizeRefusalReason } from '@pdf-core/pdfConformanceHelpers';
import { optimizeProgress, optimizeValidation } from '@pdf-core/pdfOptimization';
import { normalizePdfPageRotation, type TPdfPageQuarterRotation } from '@pdf-core/popplerPageGeometry';
import { runBrowserEngine } from './runBrowserEngine';
import { browserDocumentStore, getBrowserDocumentFileName } from '@app/platform/browserDocumentStore';
import { createBrowserStoreStagedArtifact } from '@app/platform/browser/browserStagedArtifact';
import { savePdfAsFromWorkingCopy, type IBrowserFinalizedPublication } from '@app/platform/browser-api/browserSaveTargets';
import { BrowserFileWriteOutcomeError, pickSaveTarget } from '@app/platform/browser-api/browserFilePickerAdapter';
import { encodeRgbPngFallback } from '@app/platform/browser-api/encodeRgbPngFallback';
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
    /** The host's own copy of a ready result, for the caller to release once the result is published. */
    hold: IEngineHold | undefined;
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
    /** Its staged copy is unsaved work, which the next start offers unless it is removed. */
    recoverable: boolean;
    /** Ends a preview being rendered when the candidate goes. */
    previews: AbortController;
}

/** A preview pair over the byte cap is rendered again this much smaller, a few times at most. */
const PREVIEW_SHRINK_FACTOR = 0.75;
const PREVIEW_MAX_ATTEMPTS = 4;
const PREVIEW_SKIPPABLE_ENGINE_CODES = new Set<string>(['invalid-request', 'too-large', 'no-pages']);
const PDF_CONFORMANCE_FACTS_SCHEMA = v.object({
    isSigned: v.boolean(),
    isEncrypted: v.boolean(),
    isTagged: v.boolean(),
    hasAcroForm: v.boolean(),
    hasXfa: v.boolean(),
    hasAcroFormFields: v.nullable(v.boolean()),
    needsRendering: v.nullable(v.boolean()),
    pdfaLevel: v.nullable(v.string()),
    pdfaMetadataReason: v.picklist(['present', 'absent', 'no-claim', 'too-large', 'malformed']),
}) satisfies v.GenericSchema<unknown, IPdfConformanceFactsWire>;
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

/**
 * Optimizes and stages a ready result; the caller releases its `hold` once it took the staged copy over.
 * `recoverable`: that copy itself survives a crash as unsaved work, for a candidate a person looks at.
 */
async function optimizeWorkingCopy(
    path: TDocumentRef,
    options: IPdfOptimizeOptions,
    revisionOptions: IDocumentMutationRevisionOptions | undefined,
    run: IOptimizeRun,
    { recoverable }: { recoverable: boolean },
): Promise<IOptimizedWorkingCopy> {
    const { blob, token } = await browserDocumentStore.readableRevision(path, expectedRevision(revisionOptions));
    const revision = token as TRevisionToken;
    const sourceRef = await browserDocumentStore.getSourceRef(path);
    const { report, output, hold } = await runBrowserEngine<'optimize'>({ kind: 'optimize', options }, [blob], {
        signal: run.signal,
        onProgress: optimizeProgress(run, emitBrowserPdfOptimizeProgress),
        hold: true,
    });
    const { outcome, validationError, warnings, ...sizes } = report;
    if (outcome !== 'ready') {
        await hold?.release('discard');
    }
    return storeEngineResult(hold, run.signal, async () => {
        run.signal.throwIfAborted();
        await browserDocumentStore.assertDocumentRevisionCurrent(path, revision);
        const validation = outcome === 'not-smaller' ? null : optimizeValidation(validationError, warnings);
        let stagedRef: TDocumentRef | null = null;
        if (outcome === 'ready') {
            if (!output) {
                throw new Error('Optimize did not return its candidate');
            }
            stagedRef = await browserDocumentStore.createStoredDocument(run.fileName, output, {
                ...TRANSIENT_PDF_OUTPUT,
                memoryFallback: !(await browserDocumentStore.keepsFiles()),
                unsaved: recoverable && hold !== undefined,
            });
        }
        return { outcome, revision, sourceRef, stagedRef, validation, hold, sizes };
    });
}

/** The SHA-256 of a staged candidate, read by range in the document engine. */
async function sha256OfStaged(stagedRef: TDocumentRef, signal: AbortSignal) {
    const { report } = await runBrowserEngine({ kind: 'fingerprint' }, [await browserDocumentStore.readableBlob(stagedRef)], { signal });
    return report.sha256;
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
    const optimized = await optimizeWorkingCopy(path, options, revisionOptions, run, { recoverable: false });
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
        const savedRef = await storeEngineResult(optimized.hold, signal, async () => {
            const sha256 = await sha256OfStaged(stagedRef, signal);
            return publishStaged(path, { stagedRef, sha256, validation: optimized.validation! }, optimized.revision, {
                kind: 'finalized',
                target,
                sourceRef: optimized.sourceRef,
                signal,
            }).catch(async (error: unknown) => {
                // The file has the result, whatever failed after it.
                if (error instanceof BrowserFileWriteOutcomeError && error.externalWriteCommitted) {
                    await optimized.hold?.release();
                }
                throw error;
            });
        });
        await optimized.hold?.release(savedRef ? { stored: savedRef } : 'discard');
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

/** Ends a candidate's use here; its staged copy stays in the store. */
function forgetStagedCandidate(candidate: IStagedCandidate) {
    candidate.previews.abort();
    stagedCandidates.delete(candidate.id);
    if (stagedCandidateIdByPath.get(candidate.path) === candidate.id) {
        stagedCandidateIdByPath.delete(candidate.path);
    }
}

async function removeStagedCandidate(candidate: IStagedCandidate) {
    forgetStagedCandidate(candidate);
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
        const optimized = await optimizeWorkingCopy(path, options, revisionOptions, run, { recoverable: true });
        if (optimized.outcome !== 'ready') {
            return {
                ...optimized.sizes,
                outcome: optimized.outcome,
                validation: optimized.validation,
            };
        }
        const stagedRef = optimized.stagedRef!;
        const ready = await storeEngineResult(optimized.hold, controller.signal, async () => {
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
                    recoverable: optimized.hold !== undefined,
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
                    outcome: 'ready' as const,
                    candidateId: candidate.id,
                    validation: candidate.validation,
                };
            } finally {
                if (!registered) {
                    await browserDocumentStore.remove(stagedRef).catch(() => undefined);
                }
            }
        });
        await optimized.hold?.release({ stored: stagedRef });
        return ready;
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

/** The document is at another revision than the one the candidate was made from. */
async function isCandidateOutdated(candidate: IStagedCandidate) {
    try {
        await browserDocumentStore.assertDocumentRevisionCurrent(candidate.path, candidate.revision);
        return false;
    } catch (error) {
        return isStaleRevisionError(error);
    }
}

/**
 * Removes a staged candidate; false when it was already gone or is being saved. One the document outran was not
 * refused by its reader: the finished copy is a file of its own, so a recoverable one stays for the next start.
 */
export async function discardBrowserOptimizedPdfCandidate(candidateId: string) {
    const candidate = stagedCandidates.get(candidateId);
    if (!candidate || candidate.saving) {
        return false;
    }
    if (candidate.recoverable && (await isCandidateOutdated(candidate))) {
        forgetStagedCandidate(candidate);
    } else {
        await removeStagedCandidate(candidate);
    }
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

async function readBrowserPdfConformance(blob: Blob) {
    const { report } = await runBrowserEngine(
        {
            kind: 'pdf-operation',
            options: {
                operation: 'conformance',
                afterPage: 0,
            },
        },
        [blob],
    );
    return createPdfConformanceProfile(v.parse(PDF_CONFORMANCE_FACTS_SCHEMA, report.data));
}

async function readBrowserPdfOptimizeInspection(blob: Blob) {
    const { report } = await runBrowserEngine(
        {
            kind: 'pdf-operation',
            options: {
                operation: 'inspectPdfOptimize',
            },
        },
        [blob],
    );
    return v.parse(INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA, report.data);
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
    const conformance = await readBrowserPdfConformance(blob);
    const skipReason = getPdfOptimizeRefusalReason(conformance, { allowRemovePdfa: true });
    if (skipReason) {
        throw new Error(`Optimize PDF does not rewrite a ${skipReason}: it would no longer be one.`);
    }
    const { format: _format, ...report } = await readBrowserPdfOptimizeInspection(blob);
    await browserDocumentStore.assertDocumentRevisionCurrent(path, token);
    return {
        ...report,
        fileBytes: blob.size,
        pdfaLevel: conformance.pdfaLevel,
    };
}

interface IBrowserPreviewGeometry {
    viewBox: [number, number, number, number];
    rotation: TPdfPageQuarterRotation;
    userUnit: number;
}

function isSkippablePreviewEngineError(error: unknown) {
    return hasNativeErrorCode(error) && PREVIEW_SKIPPABLE_ENGINE_CODES.has(error.code);
}

async function readBrowserPageGeometry(blob: Blob, pageNumber: number, signal: AbortSignal): Promise<IBrowserPreviewGeometry | null> {
    if (!Number.isSafeInteger(pageNumber) || pageNumber < 1) {
        return null;
    }
    const { report } = await runBrowserEngine(
        {
            kind: 'pdf-operation',
            options: {
                operation: 'getPageGeometry',
                pages: [pageNumber],
            },
        },
        [blob],
        { signal },
    );
    const geometry = decodePageGeometry(report.data);
    if (geometry === null) {
        return null;
    }
    const view = geometry.cropBox ?? geometry.mediaBox;
    if (
        ![view.x, view.y, view.width, view.height, geometry.userUnit, geometry.rotation].every(Number.isFinite) ||
        view.width <= 0 ||
        view.height <= 0 ||
        geometry.userUnit <= 0
    ) {
        return null;
    }
    return {
        viewBox: [view.x, view.y, view.x + view.width, view.y + view.height],
        rotation: normalizePdfPageRotation(geometry.rotation),
        userUnit: geometry.userUnit,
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

async function encodeRgbaTilePng(rgba: Uint8Array, width: number, height: number): Promise<Uint8Array> {
    if (rgba.byteLength !== width * height * 4) {
        throw new Error('Optimize preview rendered unexpected pixel dimensions');
    }
    if (typeof document !== 'undefined') {
        const canvas = document.createElement('canvas');
        canvas.width = width;
        canvas.height = height;
        try {
            const context = canvas.getContext('2d', { alpha: false });
            if (context && typeof ImageData !== 'undefined') {
                const pixels = new Uint8ClampedArray(width * height * 4);
                pixels.set(rgba);
                context.putImageData(new ImageData(pixels, width, height), 0, 0);
                return await encodeCanvasPng(canvas);
            }
        } finally {
            canvas.width = 0;
            canvas.height = 0;
        }
    }
    const rgb = new Uint8Array(width * height * 3);
    for (let src = 0, dst = 0; src < rgba.byteLength; src += 4, dst += 3) {
        rgb[dst] = rgba[src]!;
        rgb[dst + 1] = rgba[src + 1]!;
        rgb[dst + 2] = rgba[src + 2]!;
    }
    return encodeRgbPngFallback(width, height, rgb);
}

/**
 * The page on white at exactly `width` × `height`, rendered without annotations
 * by the shared document engine and encoded as PNG.
 */
async function renderPreviewPage(
    blob: Blob,
    pageNumber: number,
    geometry: IBrowserPreviewGeometry,
    scale: number,
    width: number,
    height: number,
    signal: AbortSignal,
) {
    const viewport = createPdfPageViewport({
        viewBox: geometry.viewBox,
        userUnit: geometry.userUnit,
        scale,
        rotation: geometry.rotation,
    });
    const { output } = await runBrowserEngine(
        {
            kind: 'pdf-operation',
            options: {
                operation: 'renderPageTile',
                pages: [pageNumber],
                payload: {
                    width,
                    height,
                    matrix: viewport.transform,
                    opaque: true,
                    slice: {
                        intent: 'none',
                    },
                },
            },
        },
        [blob],
        { signal },
    );
    signal.throwIfAborted();
    if (output === null) {
        throw new Error('Optimize preview rendered no page');
    }
    const rgba = new Uint8Array(await output.arrayBuffer());
    signal.throwIfAborted();
    return encodeRgbaTilePng(rgba, width, height);
}

/** Captures a single page of the checked source without staging a PDF. */
export async function captureBrowserPdfOptimizeDraftSample(
    path: TDocumentRef,
    pageNumber: number,
    revisionToken: TRevisionToken,
    signal: AbortSignal,
): Promise<IPdfOptimizeDraftSample | null> {
    const { blob } = await browserDocumentStore.readableRevision(path, { token: revisionToken });
    let sample: IPdfOptimizeDraftSample;
    try {
        const geometry = await readBrowserPageGeometry(blob, pageNumber, signal);
        if (geometry === null) {
            return null;
        }
        const base = createPdfPageViewport({
            viewBox: geometry.viewBox,
            userUnit: geometry.userUnit,
            scale: 1,
            rotation: geometry.rotation,
        });
        const cap = PDF_OPTIMIZE_DRAFT_MAX_DIMENSION;
        const scale = Math.min(300 / 72, cap / Math.max(base.width, base.height, 1));
        const width = Math.max(1, Math.min(cap, Math.floor(base.width * scale)));
        const height = Math.max(1, Math.min(cap, Math.floor(base.height * scale)));
        const png = await renderPreviewPage(blob, pageNumber, geometry, scale, width, height, signal);
        sample = { pageNumber, dpi: scale * 72, width, height, png };
    } catch (error) {
        if (!signal.aborted && isSkippablePreviewEngineError(error)) {
            return null;
        }
        throw error;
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
    if (signal.aborted) {
        return null;
    }
    const { blob: sourceBlob } = await browserDocumentStore.readableRevision(path, { token: candidate.revision });
    const candidateBlob = await browserDocumentStore.readableBlob(candidate.stagedRef);
    try {
        const originalGeometry = await readBrowserPageGeometry(sourceBlob, pageNumber, signal);
        const candidateGeometry = await readBrowserPageGeometry(candidateBlob, pageNumber, signal);
        if (originalGeometry === null || candidateGeometry === null) {
            return null;
        }
        const base = createPdfPageViewport({
            viewBox: originalGeometry.viewBox,
            userUnit: originalGeometry.userUnit,
            scale: 1,
            rotation: originalGeometry.rotation,
        });
        const candidateBase = createPdfPageViewport({
            viewBox: candidateGeometry.viewBox,
            userUnit: candidateGeometry.userUnit,
            scale: 1,
            rotation: candidateGeometry.rotation,
        });
        if (base.width <= 0 || base.height <= 0 || candidateBase.width <= 0 || candidateBase.height <= 0) {
            return null;
        }
        let scale = PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION / Math.max(base.width, base.height, 1);
        for (let attempt = 0; attempt < PREVIEW_MAX_ATTEMPTS; attempt += 1) {
            signal.throwIfAborted();
            const width = Math.max(1, Math.min(PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION, Math.floor(base.width * scale)));
            const height = Math.max(1, Math.min(PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION, Math.floor(base.height * scale)));
            const candidateScale = Math.min(width / candidateBase.width, height / candidateBase.height);
            const originalPng = await renderPreviewPage(sourceBlob, pageNumber, originalGeometry, scale, width, height, signal);
            const optimizedPng = await renderPreviewPage(
                candidateBlob,
                pageNumber,
                candidateGeometry,
                candidateScale,
                width,
                height,
                signal,
            );
            if (originalPng.byteLength + optimizedPng.byteLength <= PDF_OPTIMIZE_PREVIEW_MAX_BYTES) {
                return { pageNumber, width, height, originalPng, optimizedPng };
            }
            scale *= PREVIEW_SHRINK_FACTOR;
        }
        return null;
    } catch (error) {
        if (signal.aborted || isAbortError(error) || isSkippablePreviewEngineError(error)) {
            return null;
        }
        throw error;
    }
}
