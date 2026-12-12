import type {
    IDocumentMutationRevisionOptions,
    IPdfOptimizeCandidateResult,
    IPdfOptimizeDiagnostics,
    IPdfOptimizeDraftSample,
    IPdfOptimizeInspection,
    IPdfOptimizeOptions,
    IPdfOptimizePreviewPair,
    IPdfOptimizeProgress,
    IPdfOptimizeResult,
} from '@contracts/electronApiDocuments';
import {
    PDF_OPTIMIZE_DRAFT_MAX_DIMENSION,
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
import {BROWSER_QPDF_MAX_INPUT_BYTES} from '@contracts/browserQpdfEngine';
import {BROWSER_PDF_COMBINE_MAX_IMAGE_PIXELS} from '@contracts/browserPdfCombineWorker';
import {isAbortError} from '@contracts/isAbortError';
import {SerializableError} from '@contracts/serializableError';
import {getPdfLosslessOptimizationSkipReason} from '@pdf-core/pdfConformanceHelpers';
import {extractQpdfWarnings, isQpdfSuccessExitCode, QPDF_LOSSLESS_REWRITE_TIMEOUT_MS} from '@pdf-core/qpdfCommands';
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
import {AnnotationMode} from '@app/types/pdfDocument';
import {browserDocumentStore, getBrowserDocumentFileName} from '@app/platform/browserDocumentStore';
import {createBrowserStoreStagedArtifact} from '@app/platform/browser/browserStagedArtifact';
import {
    analyzeBrowserPdfConformance,
    analyzeBrowserPdfConformanceData,
    validateBrowserPdfFile,
} from '@app/platform/browser-api/browserPdfValidation';
import {savePdfAsFromWorkingCopy, type IBrowserFinalizedPublication} from '@app/platform/browser-api/browserSaveTargets';
import {BrowserFileWriteOutcomeError, pickSaveTarget} from '@app/platform/browser-api/browserFilePickerAdapter';
import {BrowserOcrRasterTooLargeError} from '@app/platform/browser-api/browserOcrRaster';
import {renderBrowserPdfRaster, streamBrowserPdfRasterTiles} from '@app/platform/browser-api/browserPdfRaster';
import {runBrowserPdfCombineWorkerRequest} from '@app/platform/browser-api/browserPdfCombineWorkerClient';
import {runBrowserQpdfOptimizeRewrite} from '@app/platform/browser-api/browserQpdfEngineClient';
import {
    classifyPdfPageImages,
    inspectPdfOptimize,
    readPdfPageCount,
    recompressPdfImages,
    replacePdfPageImages,
    sha256PdfSourceFile,
    type TAppendedPdfRevision,
} from '@app/platform/browser-api/browserPageOpsCore';
import {loadBrowserPdfDocument} from '@app/platform/browser-api/loadBrowserPdfDocument';
import {buildBrowserByteLimitError} from '@app/platform/browser-api/browserPlatformHelpers';
import {buildPdfSaveTypes} from '@app/platform/browser-api/browserFileAccepts';
import {ensurePdfExtension, getOptimizedPdfName} from '@app/platform/browser-api/browserFileName';
import {emitBrowserPdfOptimizeProgress} from '@app/platform/browser-api/documentsMenuCapability';
import {getErrorMessage} from '@app/utils/error';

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

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;
/**
 * Without store files a lossy run holds the document, each appended revision and qpdf's output in memory: about
 * four times the document, as the byte pipeline it replaces did.
 */
const OPTIMIZE_WORKING_SET_COPIES = 4;
/** Browsers report at most 8 GiB; Firefox reports nothing. */
const UNKNOWN_DEVICE_MEMORY_GIB = 4;
const MAX_REPORTED_DEVICE_MEMORY_GIB = 8;
/** A page whose images are at most this much finer than the cap is recompressed rather than rendered again. */
const DIRECT_RECOMPRESS_DPI_SLACK = 1.2;
/** Encoded scan pages are handed to one replacement pass at a time once they reach this many bytes. */
const REPLACEMENT_BATCH_BYTES = 64 * MIB;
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
 * Books the working set of a run whose passes keep their output in memory, because the store keeps no files. A
 * lossy run that would take the runs in flight past the budget is refused; a lossless run is bounded by the qpdf
 * input limit alone, but its bytes count against the runs after it. Returns the release.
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

/**
 * The transient store documents one run writes: each appended revision and the candidate. Each is a file a
 * worker writes by position, or bytes when the store keeps no files. Whatever the run did not hand over is
 * removed when it ends, however it ends.
 */
class OptimizeScratch {
    private readonly refs = new Set<TDocumentRef>();

    public constructor(private readonly fileName: string) {}

    /**
     * A new document `write` fills: it gets the store path of the document's file, or null when the store keeps
     * no files and it returns the bytes instead. Returns the document and its bytes, read by range.
     */
    public async write(label: string, write: (output: string | null) => Promise<Uint8Array | undefined>) {
        const ref = await browserDocumentStore.createStoredDocument(
            `${this.fileName}.${label}.pdf`,
            new Uint8Array(),
            TRANSIENT_PDF_OUTPUT,
        );
        this.refs.add(ref);
        await browserDocumentStore.rewrite(ref, null, (_empty, output) => write(output), {imported: true});
        return {ref, blob: await browserDocumentStore.readableBlob(ref)};
    }

    public async discard(ref: TDocumentRef) {
        this.refs.delete(ref);
        await browserDocumentStore.remove(ref).catch(() => undefined);
    }

    /** Hands `ref` to the caller, who removes it. */
    public take(ref: TDocumentRef) {
        this.refs.delete(ref);
        return ref;
    }

    public async release() {
        await Promise.all([...this.refs].map((ref) => this.discard(ref)));
    }
}

/**
 * Runs an image pass over `base` and appends what it wrote: the result is `base` and the revision, joined by
 * reference, so neither is copied. A pass that changed nothing leaves `base` and keeps no document.
 */
async function appendPass<TRevision extends TAppendedPdfRevision<'recompressImages' | 'replacePageImages'>>(
    scratch: OptimizeScratch,
    label: string,
    base: Blob,
    pass: (output: string | null) => Promise<TRevision>,
) {
    let result: TRevision | undefined;
    const revision = await scratch.write(label, async (output) => {
        result = await pass(output);
        return output === null ? (result.data ?? new Uint8Array()) : undefined;
    });
    if (!result || revision.blob.size !== result.length) {
        await scratch.discard(revision.ref);
        throw new Error(`Optimize PDF stored ${String(revision.blob.size)} bytes of a ${String(result?.length)}-byte revision`);
    }
    if (result.length === 0) {
        await scratch.discard(revision.ref);
        return {blob: base, result};
    }
    return {blob: new Blob([base, revision.blob], {type: 'application/pdf'}), result};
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

const COMBINE_ENCODE_BATCH_MAX_PAGES = 8;
const COMBINE_ENCODE_BATCH_MAX_RASTER_BYTES = 32 * 1024 * 1024;

interface IRasteredOptimizePage {
    readonly pageNumber: number;
    readonly pageSize: {widthPoints: number; heightPoints: number};
    readonly pageImage: {fileName: string; data: Uint8Array};
}

/** One page: render at `dpi` into a Netpbm raster ready for batched combiner encoding. */
async function rasterPageForCombine(
    pdf: IPdfDocument,
    pageNumber: number,
    dpi: number,
    encoding: TRasterPageEncoding,
    run: IOptimizeRun,
): Promise<IRasteredOptimizePage> {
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
    return {
        pageNumber,
        pageSize: {
            widthPoints: physicalPoints(width, dpi),
            heightPoints: physicalPoints(height, dpi),
        },
        pageImage: {
            fileName: grayscale ? 'page.pgm' : 'page.ppm',
            data: image,
        },
    };
}

async function encodeRasterBatch(
    rasteredPages: readonly IRasteredOptimizePage[],
    encoding: NonNullable<IResolvedPdfOptimizeSettings['pageRaster']>['encoding'],
    run: IOptimizeRun,
): Promise<Uint8Array> {
    const {data} = await runBrowserPdfCombineWorkerRequest(
        'combinePdfs',
        {
            inputs: [],
            wasmImagePreprocessing: {
                pageSpecs: rasteredPages.map(({pageSize, pageImage}) =>
                    encoding.kind === 'black-and-white'
                        ? {
                              kind: 'image-bw' as const,
                              pageSize,
                              image: pageImage,
                          }
                        : {
                              kind: 'image-jpeg-with-flate-fallback' as const,
                              pageSize,
                              jpegQuality: encoding.quality,
                              image: pageImage,
                          },
                ),
            },
        },
        run.signal,
        {timeoutMs: PDF_OPTIMIZE_ENCODE_TIMEOUT_MS * rasteredPages.length},
    );
    const lastPageNumber = rasteredPages[rasteredPages.length - 1]!.pageNumber;
    run.pages!.assembled = lastPageNumber;
    emit(run, 'assembling', lastPageNumber, run.pages!.total);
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
 * Desktop's raster pass in the browser: each scan page rendered at its own DPI (never finer than scanned, never
 * past the cap) and encoded one at a time, so one raw page is resident. The encoded pages go to the
 * page-replacement pass in batches of a bounded size, each appending its revision to the document.
 */
async function replaceScanPages(
    source: Blob,
    settings: IResolvedPdfOptimizeSettings,
    pageRaster: NonNullable<IResolvedPdfOptimizeSettings['pageRaster']>,
    run: IOptimizeRun,
    scratch: OptimizeScratch,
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
    let current = source;
    const replacedPages: number[] = [];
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
        return {blob: current, replacedPages, pageCount};
    }
    let batch: {pages: IReplacePageImagesInstructions['pages']; pdfs: Blob[]; bytes: number} = {pages: [], pdfs: [], bytes: 0};
    const flush = async () => {
        if (!batch.pages.length) {
            return;
        }
        const {pages, pdfs} = batch;
        batch = {pages: [], pdfs: [], bytes: 0};
        const base = current;
        const instructions = {maxByteRatio: settings.maxByteRatio, pages};
        const appended = await appendPass(scratch, 'replaced-pages', base, (output) =>
            replacePdfPageImages(base, pdfs, instructions, output, passOptions(run)),
        );
        current = appended.blob;
        replacedPages.push(...appended.result.report.pages.filter((page) => page.outcome === 'replaced').map((page) => page.pageNumber));
    };
    let pendingCombine: IRasteredOptimizePage[] = [];
    let pendingCombineBytes = 0;
    const flushCombine = async () => {
        if (pendingCombine.length === 0) {
            return;
        }
        const rastered = pendingCombine;
        pendingCombine = [];
        pendingCombineBytes = 0;
        const encoded = await encodeRasterBatch(rastered, pageRaster.encoding, run);
        const replacementIndex = batch.pdfs.length;
        batch.pdfs.push(new Blob([encoded as Uint8Array<ArrayBuffer>], {type: 'application/pdf'}));
        for (let index = 0; index < rastered.length; index += 1) {
            batch.pages.push({
                pageNumber: rastered[index]!.pageNumber,
                replacement: replacementIndex,
                replacementPageNumber: index + 1,
            });
        }
        batch.bytes += encoded.byteLength;
        if (batch.bytes >= REPLACEMENT_BATCH_BYTES) {
            await flush();
        }
    };
    const pdf = await loadBrowserPdfDocument(source, {signal: run.signal});
    try {
        pageCount = pdf.numPages;
        run.pages.total = pageCount;
        for (let pageNumber = 1; pageNumber <= pageCount; pageNumber += 1) {
            run.signal.throwIfAborted();
            const dpi = renderDpiByPage.get(pageNumber);
            if (dpi === undefined) {
                run.pages.rendered = pageNumber;
                emit(run, 'rendering', pageNumber, pageCount);
                if (pendingCombine.length === 0) {
                    run.pages.assembled = pageNumber;
                    emit(run, 'assembling', pageNumber, pageCount);
                }
                continue;
            }
            let rastered: IRasteredOptimizePage;
            try {
                rastered = await rasterPageForCombine(pdf, pageNumber, dpi, pageRaster.encoding, run);
            } catch (error) {
                if (error instanceof BrowserOcrRasterTooLargeError) {
                    run.pages.rendered = pageNumber;
                    emit(run, 'rendering', pageNumber, pageCount);
                    if (pendingCombine.length === 0) {
                        run.pages.assembled = pageNumber;
                        emit(run, 'assembling', pageNumber, pageCount);
                    }
                    continue;
                }
                throw error;
            }
            pendingCombine.push(rastered);
            pendingCombineBytes += rastered.pageImage.data.byteLength;
            if (pendingCombine.length >= COMBINE_ENCODE_BATCH_MAX_PAGES || pendingCombineBytes >= COMBINE_ENCODE_BATCH_MAX_RASTER_BYTES) {
                await flushCombine();
            }
        }
        await flushCombine();
        await flush();
    } finally {
        await pdf.loadingTask.destroy().catch(() => undefined);
    }
    return {blob: current, replacedPages, pageCount};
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

/** The envelope code a worker failure carries across the boundary, such as `too-large`. */
function errorCode(error: unknown) {
    const code: unknown = error instanceof Error ? Reflect.get(error, 'code') : undefined;
    return typeof code === 'string' ? code : undefined;
}

/** Why qpdf left no compacted copy, with the file the reader knows. */
function compactFailure(fileName: string, error: unknown) {
    const message = `Optimize PDF could not compact ${fileName}: ${getErrorMessage(error)}`;
    // A stream past wasm32 limits stays typed, as desktop's `too-large`; a full store stays a full store.
    if (errorCode(error) === 'too-large') {
        return new SerializableError({code: 'too-large', message});
    }
    if (error instanceof DOMException && error.name === 'QuotaExceededError') {
        return error;
    }
    return new Error(message, {cause: error});
}

/**
 * Optimize PDF's closing structure pass, desktop's `rewritePdfForOptimize`: qpdf's optimize rewrite
 * (`getQpdfOptimizeRewriteArgs`) of `input`, read by range, written straight into the candidate's store file.
 * It must succeed, so superseded objects never reach the candidate. Without store files the rewrite is returned
 * as bytes, within the engine's contiguous ceiling.
 */
async function compactCandidate(input: Blob, settings: IResolvedPdfOptimizeSettings, run: IOptimizeRun, scratch: OptimizeScratch) {
    const flags = {compressStreams: settings.qpdf.compressStreams, linearize: settings.qpdf.linearize};
    const options = {timeoutMs: QPDF_LOSSLESS_REWRITE_TIMEOUT_MS, signal: run.signal, priority: 'batch' as const};
    const assertRewrote = (result: {exitCode: number; stderr: string; output: Blob | Uint8Array | null}) => {
        const size = result.output instanceof Blob ? result.output.size : (result.output?.byteLength ?? 0);
        if (!isQpdfSuccessExitCode(result.exitCode) || size === 0) {
            throw new Error(
                `qpdf exited with code ${String(result.exitCode)}: ${extractQpdfWarnings(result.stderr).join('; ') || 'no output'}`,
            );
        }
    };
    try {
        return await scratch.write('optimized', async (output) => {
            if (output === null) {
                if (input.size > BROWSER_QPDF_MAX_INPUT_BYTES) {
                    throw buildBrowserByteLimitError('Optimize PDF', BROWSER_QPDF_MAX_INPUT_BYTES, 'documents', 'without browser storage');
                }
                const result = await runBrowserQpdfOptimizeRewrite(input, flags, options);
                assertRewrote(result);
                return result.output!;
            }
            assertRewrote(await runBrowserQpdfOptimizeRewrite(input, flags, {...options, outputFile: output}));
            return undefined;
        });
    } catch (error) {
        run.signal.throwIfAborted();
        if (isAbortError(error) || errorCode(error) === 'browser-byte-limit') {
            throw error;
        }
        throw compactFailure(run.fileName, error);
    }
}

/**
 * Optimize PDF's passes over one document, read by range: scan pages rendered again (lossy runs over every page),
 * embedded images recompressed, lossless image rewrites, then the compacting qpdf rewrite into the candidate.
 * Each image pass appends its revision to what the pass before it left, so a run holds no copy of the document;
 * the closing rewrite always runs and drops what the revisions superseded.
 */
async function runOptimizePasses(source: Blob, settings: IResolvedPdfOptimizeSettings, run: IOptimizeRun, scratch: OptimizeScratch) {
    const tally = createDiagnostics(settings.linearize);
    let current = source;
    let replacedPages: number[] = [];
    let pageCount: number;
    if (settings.pageRaster) {
        const replaced = await replaceScanPages(source, settings, settings.pageRaster, run, scratch);
        current = replaced.blob;
        replacedPages = replaced.replacedPages;
        pageCount = replaced.pageCount;
    } else {
        pageCount = await readPdfPageCount(source, {signal: run.signal});
        run.pages = {
            total: pageCount,
            rendered: pageCount,
            assembled: pageCount,
        };
    }
    tally.diagnostics.replacedPages = replacedPages.length;
    replacedPages.forEach((page) => tally.changedPages.add(page));
    emit(run, 'compressingImages', pageCount, pageCount);

    const recompress = async (label: string, instructions: IRecompressImagesInstructions) => {
        const base = current;
        const {blob, result} = await appendPass(scratch, label, base, (output) =>
            recompressPdfImages(base, instructions, output, passOptions(run)),
        );
        current = blob;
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
            await recompress('lossless-images', {
                losslessOnly: true,
                maxByteRatio: LOSSLESS_MAX_BYTE_RATIO,
                stripThumbnails: settings.stripThumbnails,
                // Thumbnails alone: every page's images are left as they are.
                ...(settings.losslessImageOptimization ? {} : {skipPages: Array.from({length: pageCount}, (_, index) => index + 1)}),
            });
        }
    } else {
        await recompress('recompressed-images', {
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
            await recompress('lossless-images', {
                losslessOnly: true,
                maxByteRatio: LOSSLESS_MAX_BYTE_RATIO,
                skipPages: replacedPages,
            });
        }
    }

    emit(run, 'optimizing', pageCount, pageCount);
    const candidate = await compactCandidate(current, settings, run, scratch);
    tally.diagnostics.changedPageNumbers = [...tally.changedPages]
        .sort((left, right) => left - right)
        .slice(0, PDF_OPTIMIZE_MAX_CHANGED_PAGE_NUMBERS);
    return {
        candidate,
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
 * Optimizes the working copy's bytes as they were when it started, pinned to that revision and read by range:
 * refused for a PDF whose kind a rewrite would end, and kept only when strictly smaller and valid. A ready
 * candidate is handed over as its transient store document; every other document the run wrote is removed when
 * it ends, however it ends. The signal cancels every phase.
 */
async function optimizeWorkingCopy(
    path: TDocumentRef,
    options: IPdfOptimizeOptions,
    revisionOptions: IDocumentMutationRevisionOptions | undefined,
    run: IOptimizeRun,
): Promise<IOptimizedWorkingCopy> {
    const settings = resolvePdfOptimizeSettings(toOptimizeOptions(options));
    emit(run, 'preparing', 0, 1);

    // Capture the frontier once; every pass reads this revision's file, and publication
    // is checked against this revision and source.
    const pinned = await browserDocumentStore.readableRevision(path, expectedRevision(revisionOptions));
    const revision = pinned.token as TRevisionToken;
    const source = pinned.blob;
    const sourceRef = await browserDocumentStore.getSourceRef(path);
    // With store files every pass reads and writes files; without them its output is held in memory.
    const keepsFiles = await browserDocumentStore.keepsFiles();
    if (!keepsFiles && source.size > BROWSER_QPDF_MAX_INPUT_BYTES) {
        throw buildBrowserByteLimitError('Optimize PDF', BROWSER_QPDF_MAX_INPUT_BYTES, 'documents', 'without browser storage');
    }
    const release = keepsFiles ? () => undefined : reserveOptimizeMemory(source.size, settings.mode === 'lossy');
    const scratch = new OptimizeScratch(run.fileName);
    try {
        await browserDocumentStore.assertDocumentRevisionCurrent(path, revision);
        run.signal.throwIfAborted();

        const skipReason = getPdfLosslessOptimizationSkipReason(await analyzeBrowserPdfConformanceData(source, {signal: run.signal}));
        if (skipReason) {
            throw new Error(`Optimize PDF does not rewrite a ${skipReason}: it would no longer be one.`);
        }

        const optimized = await runOptimizePasses(source, settings, run, scratch);
        const {candidate} = optimized;
        const sizes = {
            preset: options.preset,
            originalBytes: source.size,
            optimizedBytes: candidate.blob.size,
            optimizedPages: optimized.optimizedPages,
            pageCount: optimized.pageCount,
            diagnostics: optimized.diagnostics,
        };
        // The strict size gate runs before the full check, which a larger copy does not need.
        if (candidate.blob.size >= source.size) {
            emit(run, 'complete', 1, 1);
            return {outcome: 'not-smaller', revision, sourceRef, stagedRef: null, validation: null, sizes};
        }
        emit(run, 'validating', optimized.pageCount, optimized.pageCount);
        const validation = await validateBrowserPdfFile(candidate.blob, {
            fileName: run.fileName,
            signal: run.signal,
        });
        if (!validation.isValid) {
            return {outcome: 'invalid', revision, sourceRef, stagedRef: null, validation, sizes};
        }
        emit(run, 'complete', 1, 1);
        return {outcome: 'ready', revision, sourceRef, stagedRef: scratch.take(candidate.ref), validation, sizes};
    } finally {
        await scratch.release();
        release();
    }
}

/** The SHA-256 of a staged candidate, read by range in a worker. */
async function sha256OfStaged(stagedRef: TDocumentRef, signal: AbortSignal) {
    return (await sha256PdfSourceFile(await browserDocumentStore.readableBlob(stagedRef), {signal})).sha256;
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
    const stagedRef = optimized.stagedRef!;
    try {
        const savedRef = await publishStaged(
            path,
            {stagedRef, sha256: await sha256OfStaged(stagedRef, signal), validation: optimized.validation!},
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

/** Captures a single page of the checked source without staging a PDF. */
export async function captureBrowserPdfOptimizeDraftSample(
    path: TDocumentRef,
    pageNumber: number,
    revisionToken: TRevisionToken,
    signal: AbortSignal,
): Promise<IPdfOptimizeDraftSample | null> {
    const {blob} = await browserDocumentStore.readableRevision(path, {token: revisionToken});
    const pdf = await loadBrowserPdfDocument(blob, {signal});
    let sample: IPdfOptimizeDraftSample;
    try {
        if (pageNumber > pdf.numPages) {
            return null;
        }
        const page = await pdf.getPage(pageNumber);
        try {
            const base = page.getViewport({scale: 1});
            const cap = PDF_OPTIMIZE_DRAFT_MAX_DIMENSION;
            const scale = Math.min(300 / 72, cap / Math.max(base.width, base.height, 1));
            const width = Math.max(1, Math.min(cap, Math.floor(base.width * scale)));
            const height = Math.max(1, Math.min(cap, Math.floor(base.height * scale)));
            const png = await renderPreviewPage(page, scale, width, height, signal);
            sample = {pageNumber, dpi: scale * 72, width, height, png};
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
    const {blob: sourceBlob} = await browserDocumentStore.readableRevision(path, {token: candidate.revision});
    const candidateBlob = await browserDocumentStore.readableBlob(candidate.stagedRef);
    const documents: IPdfDocument[] = [];
    try {
        const original = await loadBrowserPdfDocument(sourceBlob, {signal});
        documents.push(original);
        const optimized = await loadBrowserPdfDocument(candidateBlob, {signal});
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
