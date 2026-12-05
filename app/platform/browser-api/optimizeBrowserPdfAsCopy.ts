import type {
    IDocumentMutationRevisionOptions,
    IPdfOptimizeCandidateResult,
    IPdfOptimizeDiagnostics,
    IPdfOptimizeInspection,
    IPdfOptimizeOptions,
    IPdfOptimizePreviewPair,
    IPdfOptimizeProgress,
    IPdfOptimizeResult,
} from '@contracts/electronApiDocuments';
import {
    PDF_OPTIMIZE_MAX_CHANGED_PAGE_NUMBERS,
    PDF_OPTIMIZE_PREVIEW_MAX_BYTES,
    PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION,
} from '@contracts/electronApiDocuments';
import type {IPdfValidationResult} from '@contracts/pdfConformance';
import type {TDocumentRef} from '@contracts/documentRef';
import {createRequestId, type TRequestId} from '@contracts/shared';
import type {
    IClassifyPageImagesReport,
    IRecompressImagesInstructions,
    IReplacePageImagesInstructions,
} from '@contracts/browserPageOpsWriters';
import type {IPdfDocument, IPdfPage} from '@app/types/pdfDocument';
import {BROWSER_PAGE_OPS_MAX_REQUEST_BYTES} from '@contracts/browserPageOpsLimits';
import {BROWSER_QPDF_MAX_INPUT_BYTES} from '@contracts/browserQpdfEngine';
import {INSTRUCTED_REQUEST_HEADER} from '@contracts/browserPageOpsWasm.generated';
import {BROWSER_PDF_COMBINE_MAX_IMAGE_PIXELS} from '@contracts/browserPdfCombineWorker';
import {isAbortError} from '@contracts/isAbortError';
import {getPdfLosslessOptimizationSkipReason} from '@pdf-core/pdfConformanceHelpers';
import {
    LOSSLESS_MAX_BYTE_RATIO,
    PDF_OPTIMIZE_ENCODE_TIMEOUT_MS,
    PDF_OPTIMIZE_PASS_TIMEOUT_MS,
    PDF_OPTIMIZE_RENDER_TIMEOUT_MS,
    resolveEffectiveRenderDpi,
    resolvePdfOptimizePercent,
    resolvePdfOptimizeSettings,
    type IPdfOptimizePageWork,
    type IResolvedPdfOptimizeSettings,
    type TRasterPageEncoding,
} from '@pdf-core/pdfOptimization';
import {AnnotationMode} from '@app/services/pdfjs/runtimeLib';
import {browserDocumentStore, getBrowserDocumentFileName} from '@app/platform/browserDocumentStore';
import {createBrowserStoreStagedArtifact, sha256Hex} from '@app/platform/browser/browserStagedArtifact';
import {
    analyzeBrowserPdfConformance,
    analyzeBrowserPdfConformanceData,
    validateBrowserPdfData,
} from '@app/platform/browser-api/browserPdfValidation';
import {
    finishBrowserPdfOptimizeCandidate,
    savePdfAsFromWorkingCopy,
    type IBrowserFinalizedPublication,
} from '@app/platform/browser-api/browserSaveTargets';
import {BrowserFileWriteOutcomeError, pickSaveTarget} from '@app/platform/browser-api/browserFilePickerAdapter';
import {BrowserOcrRasterTooLargeError} from '@app/platform/browser-api/browserOcrRaster';
import {renderBrowserPdfRaster, streamBrowserPdfRasterTiles} from '@app/platform/browser-api/browserPdfRaster';
import {runBrowserPdfCombineWorkerRequest} from '@app/platform/browser-api/browserPdfCombineWorkerClient';
import {
    classifyPdfPageImages,
    inspectPdfOptimize,
    readPdfPageCount,
    recompressPdfImages,
    replacePdfPageImages,
} from '@app/platform/browser-api/browserPageOpsCore';
import {loadBrowserPdfjsDocument} from '@app/platform/browser-api/loadBrowserPdfjsDocument';
import {buildBrowserByteLimitError} from '@app/platform/browser-api/browserPlatformHelpers';
import {buildPdfSaveTypes} from '@app/platform/browser-api/browserFileAccepts';
import {ensurePdfExtension, getOptimizedPdfName} from '@app/platform/browser-api/browserFileName';
import {emitBrowserPdfOptimizeProgress} from '@app/platform/browser-api/documentsMenuCapability';

type TRevisionToken = NonNullable<IDocumentMutationRevisionOptions['expectedDocumentRevisionToken']>;
type TPickedSaveTarget = IBrowserFinalizedPublication['target'];

interface IOptimizeRun {
    requestId: TRequestId;
    preset: IPdfOptimizeOptions['preset'];
    signal: AbortSignal;
    fileName: string;
    pages?: IPdfOptimizePageWork;
}

/** What one optimization of a working copy's pinned revision produced. */
interface IOptimizedWorkingCopy {
    outcome: 'ready' | 'not-smaller' | 'invalid';
    revision: TRevisionToken;
    sourceRef: string;
    bytes: Uint8Array;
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

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;
/**
 * A lossy run holds the source, the document with each appended revision, the
 * copy qpdf rewrites and qpdf's output at once: about four times the source.
 */
const OPTIMIZE_WORKING_SET_COPIES = 4;
/** Browsers report at most 8 GiB; Firefox reports nothing. */
const UNKNOWN_DEVICE_MEMORY_GIB = 4;
const MAX_REPORTED_DEVICE_MEMORY_GIB = 8;
/** A page whose images are at most this much finer than the cap is recompressed rather than rendered again. */
const DIRECT_RECOMPRESS_DPI_SLACK = 1.2;
/** A preview pair over the byte cap is rendered again this much smaller, a few times at most. */
const PREVIEW_SHRINK_FACTOR = 0.75;
const PREVIEW_MAX_ATTEMPTS = 4;

const stagedCandidates = new Map<string, IStagedCandidate>();
const stagedCandidateIdByPath = new Map<TDocumentRef, string>();
const activeRuns = new Map<TRequestId, AbortController>();
let reservedOptimizeBytes = 0;

function emit(run: IOptimizeRun, phase: IPdfOptimizeProgress['phase'], processed: number, total: number) {
    const normalizedTotal = Math.max(1, Math.trunc(total));
    emitBrowserPdfOptimizeProgress({
        requestId: run.requestId,
        preset: run.preset,
        phase,
        processed: Math.max(0, Math.min(normalizedTotal, Math.trunc(processed))),
        total: normalizedTotal,
        percent: resolvePdfOptimizePercent(phase, run.pages),
    });
}

/**
 * How many bytes concurrent lossy runs may hold together: a quarter of the
 * device's memory, never under 512 MiB.
 */
export function resolveBrowserOptimizeMemoryBudgetBytes(
    deviceMemory = (globalThis.navigator as (Navigator & {deviceMemory?: number}) | undefined)?.deviceMemory,
) {
    const gib =
        typeof deviceMemory === 'number' && Number.isFinite(deviceMemory) && deviceMemory > 0
            ? Math.min(deviceMemory, MAX_REPORTED_DEVICE_MEMORY_GIB)
            : UNKNOWN_DEVICE_MEMORY_GIB;
    return Math.max(512 * MIB, (gib * GIB) / 4);
}

/**
 * Books a run's working set before it reads the whole document. A lossy run
 * that would take the runs in flight past the budget is refused; a lossless
 * run is bounded by the qpdf input limit alone, but its bytes count against
 * the runs after it. Returns the release.
 */
function reserveOptimizeMemory(sourceBytes: number, enforceBudget: boolean) {
    const bytes = sourceBytes * OPTIMIZE_WORKING_SET_COPIES;
    const budget = resolveBrowserOptimizeMemoryBudgetBytes();
    if (enforceBudget && reservedOptimizeBytes + bytes > budget) {
        const available = Math.max(0, Math.floor((budget - reservedOptimizeBytes) / OPTIMIZE_WORKING_SET_COPIES));
        throw buildBrowserByteLimitError('Optimize PDF', available, 'documents', 'with this preset on this device');
    }
    reservedOptimizeBytes += bytes;
    let released = false;
    return () => {
        if (!released) {
            released = true;
            reservedOptimizeBytes -= bytes;
        }
    };
}

/** The size of one instructed page-ops request, exactly as the engine frames it. */
function instructedRequestBytes(base: Uint8Array, instructionsJsonBytes: number, attachmentBytes = 0) {
    return INSTRUCTED_REQUEST_HEADER.bytes + base.byteLength + instructionsJsonBytes + attachmentBytes;
}

function jsonBytes(value: unknown) {
    return new TextEncoder().encode(JSON.stringify(value)).byteLength;
}

function assertInstructedRequestFits(bytes: number) {
    if (bytes > BROWSER_PAGE_OPS_MAX_REQUEST_BYTES) {
        throw buildBrowserByteLimitError('Optimize PDF', BROWSER_PAGE_OPS_MAX_REQUEST_BYTES, 'inputs');
    }
}

/**
 * A writer returns the revision to append; an empty one leaves `base` as it
 * is. The whole document must fit the next consumer before it is allocated.
 */
function append(base: Uint8Array, suffix: Uint8Array, nextConsumerMaxBytes: number) {
    if (!suffix.byteLength) {
        return base;
    }
    if (base.byteLength + suffix.byteLength > nextConsumerMaxBytes) {
        throw buildBrowserByteLimitError('Optimize PDF', nextConsumerMaxBytes, 'inputs');
    }
    const next = new Uint8Array(base.byteLength + suffix.byteLength);
    next.set(base);
    next.set(suffix, base.byteLength);
    return next;
}

function toPdfBlob(bytes: Uint8Array) {
    return new Blob([bytes as Uint8Array<ArrayBuffer>], {type: 'application/pdf'});
}

function readNetpbmSize(image: Uint8Array) {
    const header = new TextDecoder('latin1').decode(image.subarray(0, 40));
    const match = /^P[56]\n(\d+) (\d+)\n255\n/u.exec(header);
    if (!match) {
        throw new Error('Optimize rendered a page that is not an 8-bit Netpbm image');
    }
    return {
        width: Number(match[1]),
        height: Number(match[2]),
        offset: match[0].length,
    };
}

function physicalPoints(pixels: number, dpi: number) {
    return Number(((pixels / dpi) * 72).toFixed(6));
}

function passOptions(run: IOptimizeRun) {
    return {
        signal: run.signal,
        timeoutMs: PDF_OPTIMIZE_PASS_TIMEOUT_MS,
        requireWorker: true,
    };
}

/** One page: render at `dpi`, then encode it with desktop's combiner route. */
async function encodePage(pdf: IPdfDocument, pageNumber: number, dpi: number, encoding: TRasterPageEncoding, run: IOptimizeRun) {
    const grayscale = encoding.kind === 'black-and-white' || encoding.grayscale;
    const page = await pdf.getPage(pageNumber);
    let image: Uint8Array;
    try {
        // As desktop's pdftoppm -cropbox -hide-annotations: the page view on
        // white, annotations left live on the page.
        const raster = await renderBrowserPdfRaster(
            page,
            page.getViewport({scale: dpi / 72}),
            AbortSignal.any([run.signal, AbortSignal.timeout(PDF_OPTIMIZE_RENDER_TIMEOUT_MS)]),
            {
                netpbm: grayscale ? 'gray' : 'rgb',
                annotationMode: AnnotationMode.DISABLE,
                // Tiles bound every canvas, so only desktop's per-image pixel limit bounds the page.
                maxPixels: BROWSER_PDF_COMBINE_MAX_IMAGE_PIXELS,
                maxDimensionPx: Number.POSITIVE_INFINITY,
                tooLarge: (width, height) => new BrowserOcrRasterTooLargeError(width, height, BROWSER_PDF_COMBINE_MAX_IMAGE_PIXELS),
            },
        );
        if (!(raster.image instanceof Uint8Array)) {
            throw new Error('Optimize expected an assembled page raster');
        }
        image = raster.image;
    } finally {
        page.cleanup();
    }
    run.pages!.rendered = pageNumber;
    emit(run, 'rendering', pageNumber, run.pages!.total);
    const {width, height} = readNetpbmSize(image);
    const pageSize = {
        widthPoints: physicalPoints(width, dpi),
        heightPoints: physicalPoints(height, dpi),
    };
    const pageImage = {
        fileName: grayscale ? 'page.pgm' : 'page.ppm',
        data: image,
    };
    const {data} = await runBrowserPdfCombineWorkerRequest(
        'combinePdfs',
        {
            inputs: [],
            wasmImagePreprocessing: {
                pageSpecs: [
                    encoding.kind === 'black-and-white'
                        ? {
                              kind: 'image-bw',
                              pageSize,
                              image: pageImage,
                          }
                        : {
                              kind: 'image-jpeg-with-flate-fallback',
                              pageSize,
                              jpegQuality: encoding.quality,
                              image: pageImage,
                          },
                ],
            },
        },
        run.signal,
        {timeoutMs: PDF_OPTIMIZE_ENCODE_TIMEOUT_MS},
    );
    run.pages!.assembled = pageNumber;
    emit(run, 'assembling', pageNumber, run.pages!.total);
    return data;
}

/**
 * A scan page whose one image `recompress-images` admits is left to that pass,
 * which re-encodes the image instead of the whole page, when the pass would
 * treat it as rendering would: same colors, Flate images included, and the
 * image no finer than the cap allows (or no cap).
 */
function isDirectRecompressPage(page: IClassifyPageImagesReport['pages'][number], settings: IResolvedPdfOptimizeSettings) {
    return (
        page.directRecompressEligible === true &&
        settings.colorMode !== 'blackAndWhite' &&
        settings.recompressFlateImages &&
        (settings.maxDpi === null ||
            (typeof page.sourceDpi === 'number' && page.sourceDpi <= settings.maxDpi * DIRECT_RECOMPRESS_DPI_SLACK))
    );
}

/**
 * Desktop's raster pass in the browser: each scan page rendered at its own
 * DPI (never finer than scanned, never past the cap) and encoded one at a
 * time, so one raw page is resident, then one page-replacement pass.
 */
async function replaceScanPages(
    source: Uint8Array,
    settings: IResolvedPdfOptimizeSettings,
    pageRaster: NonNullable<IResolvedPdfOptimizeSettings['pageRaster']>,
    run: IOptimizeRun,
) {
    const classification = await classifyPdfPageImages(source, [], passOptions(run));
    const renderDpiByPage = new Map<number, number>();
    for (const page of classification.pages) {
        if (page.outcome !== 'eligible' || isDirectRecompressPage(page, settings)) {
            continue;
        }
        const dpi = resolveEffectiveRenderDpi(pageRaster.maxDpi, page.sourceDpi, settings.imageScale);
        if (dpi !== null) {
            renderDpiByPage.set(page.pageNumber, dpi);
        }
    }
    const attachments: Uint8Array[] = [];
    const pages: IReplacePageImagesInstructions['pages'] = [];
    let pageCount = classification.pageCount;
    run.pages = {
        total: pageCount,
        rendered: 0,
        assembled: 0,
    };
    emit(run, 'rendering', 0, pageCount);
    if (renderDpiByPage.size === 0) {
        run.pages.rendered = pageCount;
        emit(run, 'rendering', pageCount, pageCount);
        run.pages.assembled = pageCount;
        emit(run, 'assembling', pageCount, pageCount);
    } else {
        const pdf = await loadBrowserPdfjsDocument(new Blob([source.slice()], {type: 'application/pdf'}), {
            signal: run.signal,
        });
        try {
            pageCount = pdf.numPages;
            run.pages.total = pageCount;
            let instructionsBytes = jsonBytes({maxByteRatio: settings.maxByteRatio, pages: []});
            let attachmentBytes = 0;
            for (let pageNumber = 1; pageNumber <= pageCount; pageNumber += 1) {
                run.signal.throwIfAborted();
                const dpi = renderDpiByPage.get(pageNumber);
                if (dpi === undefined) {
                    run.pages.rendered = pageNumber;
                    emit(run, 'rendering', pageNumber, pageCount);
                    run.pages.assembled = pageNumber;
                    emit(run, 'assembling', pageNumber, pageCount);
                    continue;
                }
                let encoded: Uint8Array;
                try {
                    encoded = await encodePage(pdf, pageNumber, dpi, pageRaster.encoding, run);
                } catch (error) {
                    if (error instanceof BrowserOcrRasterTooLargeError) {
                        run.pages.rendered = pageNumber;
                        emit(run, 'rendering', pageNumber, pageCount);
                        run.pages.assembled = pageNumber;
                        emit(run, 'assembling', pageNumber, pageCount);
                        continue;
                    }
                    throw error;
                }
                const mapping = {
                    pageNumber,
                    replacement: attachments.length,
                    replacementPageNumber: 1,
                };
                const nextInstructionsBytes = instructionsBytes + jsonBytes(mapping) + (pages.length ? 1 : 0);
                const nextAttachmentBytes = attachmentBytes + 4 + encoded.byteLength;
                // The replacement request carries the base and every encoded page;
                // past the engine's frame, the remaining pages keep their content.
                if (instructedRequestBytes(source, nextInstructionsBytes, nextAttachmentBytes) > BROWSER_PAGE_OPS_MAX_REQUEST_BYTES) {
                    break;
                }
                attachments.push(encoded);
                pages.push(mapping);
                instructionsBytes = nextInstructionsBytes;
                attachmentBytes = nextAttachmentBytes;
            }
        } finally {
            await pdf.loadingTask.destroy().catch(() => undefined);
        }
    }
    if (!pages.length) {
        return {
            bytes: source,
            replacedPages: [] as number[],
            pageCount,
        };
    }
    const instructions = {
        maxByteRatio: settings.maxByteRatio,
        pages,
    };
    assertInstructedRequestFits(
        instructedRequestBytes(
            source,
            jsonBytes(instructions),
            attachments.reduce((total, attachment) => total + 4 + attachment.byteLength, 0),
        ),
    );
    const replaced = await replacePdfPageImages(source, attachments, instructions, passOptions(run));
    attachments.length = 0;
    return {
        bytes: append(source, replaced.data, BROWSER_QPDF_MAX_INPUT_BYTES),
        replacedPages: replaced.report.pages.filter((page) => page.outcome === 'replaced').map((page) => page.pageNumber),
        pageCount,
    };
}

function createDiagnostics(linearizeRequested: boolean) {
    return {
        diagnostics: {
            replacedPages: 0,
            recompressedImages: 0,
            flateConvertedImages: 0,
            losslessJpegStripped: 0,
            losslessBilevelReencoded: 0,
            thumbnailsStripped: 0,
            linearizeRequested,
            changedPageNumbers: [] as number[],
        } satisfies IPdfOptimizeDiagnostics,
        changedPages: new Set<number>(),
    };
}

/**
 * Optimize PDF's passes over one document's bytes, shared by the staged
 * candidate and the legacy copy: scan pages rendered again (lossy runs over
 * every page), embedded images recompressed, lossless image rewrites, then the
 * compacting qpdf rewrite. A pass that appended a revision makes the rewrite
 * mandatory, so the superseded objects are dropped.
 */
async function runOptimizePasses(source: Uint8Array, settings: IResolvedPdfOptimizeSettings, run: IOptimizeRun) {
    const tally = createDiagnostics(settings.linearize);
    let bytes = source;
    let replacedPages: number[] = [];
    let pageCount: number;
    if (settings.pageRaster) {
        const replaced = await replaceScanPages(source, settings, settings.pageRaster, run);
        bytes = replaced.bytes;
        replacedPages = replaced.replacedPages;
        pageCount = replaced.pageCount;
    } else {
        pageCount = await readPdfPageCount(toPdfBlob(source), {signal: run.signal});
        run.pages = {
            total: pageCount,
            rendered: pageCount,
            assembled: pageCount,
        };
    }
    tally.diagnostics.replacedPages = replacedPages.length;
    replacedPages.forEach((page) => tally.changedPages.add(page));
    emit(run, 'compressingImages', pageCount, pageCount);

    const recompress = async (instructions: IRecompressImagesInstructions) => {
        assertInstructedRequestFits(instructedRequestBytes(bytes, jsonBytes(instructions)));
        const result = await recompressPdfImages(bytes, instructions, passOptions(run));
        bytes = append(bytes, result.data, BROWSER_QPDF_MAX_INPUT_BYTES);
        const {summary} = result.report;
        if (summary) {
            tally.diagnostics.recompressedImages += summary.jpegRecompressed;
            tally.diagnostics.flateConvertedImages += summary.flateConverted;
            tally.diagnostics.losslessJpegStripped += summary.losslessJpegStripped;
            tally.diagnostics.losslessBilevelReencoded += summary.losslessBilevelReencoded;
            tally.diagnostics.thumbnailsStripped += summary.thumbnailsStripped;
        } else if (!instructions.losslessOnly) {
            tally.diagnostics.recompressedImages += result.report.images.filter((image) => image.outcome === 'recompressed').length;
        }
        result.report.pages.forEach((page) => tally.changedPages.add(page));
    };
    if (settings.mode === 'lossless') {
        if (settings.losslessImageOptimization || settings.stripThumbnails) {
            await recompress({
                losslessOnly: true,
                maxByteRatio: LOSSLESS_MAX_BYTE_RATIO,
                stripThumbnails: settings.stripThumbnails,
                // Thumbnails alone: every page's images are left as they are.
                ...(settings.losslessImageOptimization ? {} : {skipPages: Array.from({length: pageCount}, (_, index) => index + 1)}),
            });
        }
    } else {
        await recompress({
            targetDpi: settings.maxDpi,
            quality: settings.jpegQuality,
            colorMode: settings.imageColorMode,
            recompressFlateImages: settings.recompressFlateImages,
            ...(settings.imageScale < 1 ? {imageScale: settings.imageScale} : {}),
            stripThumbnails: settings.stripThumbnails,
            maxByteRatio: settings.maxByteRatio,
            skipPages: replacedPages,
        });
        if (settings.losslessImageOptimization) {
            await recompress({
                losslessOnly: true,
                maxByteRatio: LOSSLESS_MAX_BYTE_RATIO,
                skipPages: replacedPages,
            });
        }
    }

    emit(run, 'optimizing', pageCount, pageCount);
    const compacted = await finishBrowserPdfOptimizeCandidate(bytes, {
        fileName: run.fileName,
        compressStreams: settings.qpdf.compressStreams,
        linearize: settings.qpdf.linearize,
        requireRewrite: true,
        signal: run.signal,
    });
    tally.diagnostics.changedPageNumbers = [...tally.changedPages]
        .sort((left, right) => left - right)
        .slice(0, PDF_OPTIMIZE_MAX_CHANGED_PAGE_NUMBERS);
    return {
        bytes: compacted ?? bytes,
        pageCount,
        optimizedPages: tally.changedPages.size,
        diagnostics: tally.diagnostics,
    };
}

/** The revision a caller expects, when it named one; otherwise the current revision is pinned. */
function expectedRevision(revisionOptions: IDocumentMutationRevisionOptions | undefined) {
    const token = revisionOptions?.expectedDocumentRevisionToken;
    return token ? {token} : undefined;
}

/** Bounds a request's settings to what `resolvePdfOptimizeSettings` reads; the rest of the request is dropped. */
function toOptimizeOptions(options: IPdfOptimizeOptions): IPdfOptimizeOptions {
    return {
        preset: options.preset,
        ...(options.settings ? {settings: options.settings} : {}),
    };
}

/**
 * Optimizes the working copy's bytes as they were when it started, pinned to
 * that revision: refused for a PDF whose kind a rewrite would end, and kept
 * only when strictly smaller and valid. The signal cancels every phase.
 */
async function optimizeWorkingCopy(
    path: TDocumentRef,
    options: IPdfOptimizeOptions,
    revisionOptions: IDocumentMutationRevisionOptions | undefined,
    run: IOptimizeRun,
): Promise<IOptimizedWorkingCopy> {
    const settings = resolvePdfOptimizeSettings(toOptimizeOptions(options));
    emit(run, 'preparing', 0, 1);

    // Capture the frontier once; every pass reads these bytes, and publication
    // is checked against this revision and source.
    const pinned = await browserDocumentStore.readableRevision(path, expectedRevision(revisionOptions));
    const revision = pinned.token as TRevisionToken;
    const sourceRef = await browserDocumentStore.getSourceRef(path);
    if (pinned.blob.size > BROWSER_QPDF_MAX_INPUT_BYTES) {
        throw buildBrowserByteLimitError('Optimize PDF', BROWSER_QPDF_MAX_INPUT_BYTES, 'documents');
    }
    const release = reserveOptimizeMemory(pinned.blob.size, settings.mode === 'lossy');
    try {
        const source = new Uint8Array(await pinned.blob.arrayBuffer());
        await browserDocumentStore.assertDocumentRevisionCurrent(path, revision);
        run.signal.throwIfAborted();

        const skipReason = getPdfLosslessOptimizationSkipReason(await analyzeBrowserPdfConformanceData(source, {signal: run.signal}));
        if (skipReason) {
            throw new Error(`Optimize PDF does not rewrite a ${skipReason}: it would no longer be one.`);
        }

        const optimized = await runOptimizePasses(source, settings, run);
        const sizes = {
            preset: options.preset,
            originalBytes: source.byteLength,
            optimizedBytes: optimized.bytes.byteLength,
            optimizedPages: optimized.optimizedPages,
            pageCount: optimized.pageCount,
            diagnostics: optimized.diagnostics,
        };
        // The strict size gate runs before the full check, which a larger copy does not need.
        if (optimized.bytes.byteLength >= source.byteLength) {
            emit(run, 'complete', 1, 1);
            return {outcome: 'not-smaller', revision, sourceRef, bytes: optimized.bytes, validation: null, sizes};
        }
        emit(run, 'validating', optimized.pageCount, optimized.pageCount);
        const validation = await validateBrowserPdfData(optimized.bytes, {
            fileName: run.fileName,
            signal: run.signal,
        });
        if (validation.isValid) {
            emit(run, 'complete', 1, 1);
        }
        return {
            outcome: validation.isValid ? 'ready' : 'invalid',
            revision,
            sourceRef,
            bytes: optimized.bytes,
            validation,
            sizes,
        };
    } finally {
        release();
    }
}

async function stageOptimizedBytes(fileName: string, bytes: Uint8Array) {
    return browserDocumentStore.createStoredDocument(`${fileName}.staged-optimize.pdf`, bytes, {
        mimeType: 'application/pdf',
        saveKind: 'pdf',
        kind: 'output',
        retention: 'transient',
    });
}

async function publishStaged(
    path: TDocumentRef,
    staged: {stagedRef: TDocumentRef; sha256: string; validation: IPdfValidationResult},
    revision: TRevisionToken,
    publication: IBrowserFinalizedPublication,
) {
    const stagedOutput = await createBrowserStoreStagedArtifact(browserDocumentStore, staged.stagedRef, {
        leaseId: crypto.randomUUID(),
        sha256: staged.sha256,
        validations: {
            qpdfCheck: true,
            qpdfResult: staged.validation,
            tailCheck: false,
            semanticCheck: false,
            fsynced: false,
        },
    });
    return savePdfAsFromWorkingCopy(
        path,
        {stagedOutput, forbidOverwriteOriginal: true},
        {expectedDocumentRevisionToken: revision},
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
            ...(optimized.outcome === 'invalid' ? {optimizedBytes: null} : {}),
        };
    }
    const stagedRef = await stageOptimizedBytes(target.fileName, optimized.bytes);
    try {
        const savedRef = await publishStaged(
            path,
            {stagedRef, sha256: await sha256Hex(optimized.bytes), validation: optimized.validation!},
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
        const sha256 = await sha256Hex(optimized.bytes);
        controller.signal.throwIfAborted();
        const stagedRef = await stageOptimizedBytes(run.fileName, optimized.bytes);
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
        let registered = false;
        try {
            if (controller.signal.aborted) {
                controller.signal.throwIfAborted();
            }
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
        } finally {
            if (!registered) {
                await browserDocumentStore.remove(stagedRef).catch(() => undefined);
            }
        }
        return {
            ...candidate.sizes,
            outcome: 'ready',
            candidateId: candidate.id,
            validation: candidate.validation,
        };
    } catch (error) {
        if (controller.signal.aborted || isAbortError(error)) {
            const {path: _path, ...cancelled} = cancelledResult(options.preset);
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
        return {canceled: false};
    }
    controller.abort(new DOMException('Optimize PDF was canceled', 'AbortError'));
    return {canceled: true};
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
    const {blob, token} = await browserDocumentStore.readableRevision(path, expectedRevision(revisionOptions));
    const skipReason = getPdfLosslessOptimizationSkipReason(await analyzeBrowserPdfConformance(path));
    if (skipReason) {
        throw new Error(`Optimize PDF does not rewrite a ${skipReason}: it would no longer be one.`);
    }
    const {format: _format, ...report} = await inspectPdfOptimize(blob, {timeoutMs: PDF_OPTIMIZE_PASS_TIMEOUT_MS});
    await browserDocumentStore.assertDocumentRevisionCurrent(path, token);
    return {
        ...report,
        fileBytes: blob.size,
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
    const encoded: {png: Uint8Array | null} = {png: null};
    await streamBrowserPdfRasterTiles(page, page.getViewport({scale}), signal, {
        annotationMode: AnnotationMode.DISABLE,
        // The exact pixel size, so a scale's rounding cannot ask for one pixel past the cap.
        region: {x: 0, y: 0, width, height},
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
    const {blob: sourceBlob} = await browserDocumentStore.readableRevision(path, {token: candidate.revision});
    const candidateBlob = await browserDocumentStore.readableBlob(candidate.stagedRef);
    const documents: IPdfDocument[] = [];
    try {
        const original = await loadBrowserPdfjsDocument(sourceBlob, {signal});
        documents.push(original);
        const optimized = await loadBrowserPdfjsDocument(candidateBlob, {signal});
        documents.push(optimized);
        if (pageNumber > original.numPages || pageNumber > optimized.numPages) {
            return null;
        }
        const originalPage = await original.getPage(pageNumber);
        const optimizedPage = await optimized.getPage(pageNumber);
        try {
            const base = originalPage.getViewport({scale: 1});
            const candidateBase = optimizedPage.getViewport({scale: 1});
            let scale = PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION / Math.max(base.width, base.height, 1);
            for (let attempt = 0; attempt < PREVIEW_MAX_ATTEMPTS; attempt += 1) {
                const width = Math.max(1, Math.min(PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION, Math.floor(base.width * scale)));
                const height = Math.max(1, Math.min(PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION, Math.floor(base.height * scale)));
                const candidateScale = Math.min(width / candidateBase.width, height / candidateBase.height);
                const originalPng = await renderPreviewPage(originalPage, scale, width, height, signal);
                const optimizedPng = await renderPreviewPage(optimizedPage, candidateScale, width, height, signal);
                if (originalPng.byteLength + optimizedPng.byteLength <= PDF_OPTIMIZE_PREVIEW_MAX_BYTES) {
                    return {pageNumber, width, height, originalPng, optimizedPng};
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
