import {randomUUID} from 'node:crypto';
import {mkdtemp, open, readdir, rename, rm, stat} from 'node:fs/promises';
import {join} from 'node:path';
import type {IOcrPageSizeInches} from '@electron/features/ocr/pipeline/pdfPageSizeProbe';
import type {IOcrPipelinePaths, TWorkerLog} from '@electron/features/ocr/pipeline/types';
import {runDesktopQpdfWasm} from '@electron/native-tools/qpdfWasmWorkerClient';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {isAbortError} from '@electron/utils/abort';
import {getErrorMessage} from '@electron/utils/error';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {chainJobBrokerRunContext, mainJobBroker, type IJobBrokerRunContext, type JobBroker} from '@electron/resources/jobBroker';
import {
    createScanCleanupRasterBatchRenderer,
    type IScanCleanupRasterBatchTarget,
} from '@electron/features/scan-cleanup/public/createScanCleanupRasterBatchRenderer';
import {buildPdftoppmRenderArgs, createScanCleanupRenderers} from '@evb/scan-cleanup/adapters/createScanCleanupRenderers';
import type {IScanCleanupRasterRenderLimits, TScanCleanupRenderPage} from '@evb/scan-cleanup/core/types';
import {
    buildQpdfCanonicalRotationArgs,
    findPopplerRotationMismatches,
    normalizePopplerPdfInfoRotation,
    parsePopplerPdfInfoRotations,
    resolvePopplerPageRenderPlan,
    scalePdfDpiForPoppler,
    type IPopplerPixelSlice,
    type IPopplerRotationMismatch,
} from '@pdf-core/popplerPageGeometry';
export {buildPopplerEnv} from '@electron/native-tools/buildPopplerEnv';

const QPDF_TIMEOUT_MS = 2 * 60 * 1000;
const OCR_MAX_RASTER_PIXELS = 45_000_000;
const OCR_MAX_RASTER_DIMENSION_PX = 40_000;
const MIB = 1024 * 1024;
/** Poppler's own working memory beside the page it is rasterizing. */
const PDFTOPPM_BASE_RESIDENT_BYTES = 64 * MIB;
const PPM_RGB_CHANNELS = 3;
/** OCR reads every annotation's appearance, as the browser's PDF.js render does; Scan Cleanup does not. */
const OCR_RASTER_ANNOTATIONS = 'include';

export interface IPreparedPopplerPdf {
    pdfPath: string;
    warnings: string[];
}

function createPopplerRenderers(brokerRun?: IJobBrokerRunContext) {
    const runCommand: typeof runNativeToolCommand =
        brokerRun === undefined
            ? runNativeToolCommand
            : (command, args, options) => {
                  const {onTerminationProof: innerProof, ...restOptions} = options ?? {};
                  return runNativeToolCommand(command, args, {
                      ...restOptions,
                      brokerRun: chainJobBrokerRunContext(brokerRun, innerProof),
                  });
              };
    return createScanCleanupRenderers(
        runCommand,
        {
            maxDimensionPx: OCR_MAX_RASTER_DIMENSION_PX,
            maxPixels: OCR_MAX_RASTER_PIXELS,
        },
        (error) => getUnprovenNativeTerminationDetail(error) !== undefined,
    );
}

const defaultRenderers = createPopplerRenderers();

export type TElectronRenderPdfPage = (...args: [...Parameters<TScanCleanupRenderPage>, brokerRun?: IJobBrokerRunContext]) => Promise<void>;

export const renderPdfPageToPng: TElectronRenderPdfPage = (...args) => {
    const brokerRun = args[13];
    const baseArgs = args.slice(0, 13) as Parameters<TScanCleanupRenderPage>;
    return (brokerRun === undefined ? defaultRenderers : createPopplerRenderers(brokerRun)).renderPage(...baseArgs);
};

export const renderPdfPageToPpm: TElectronRenderPdfPage = (...args) => {
    const brokerRun = args[13];
    const baseArgs = args.slice(0, 13) as Parameters<TScanCleanupRenderPage>;
    return (brokerRun === undefined ? defaultRenderers : createPopplerRenderers(brokerRun)).renderPagePpm(...baseArgs);
};

// Most PDFs are directly readable by Poppler. Keep normalization as repair,
// not a full-document copy paid by every single-page OCR request. The engine
// reads Poppler's own PPM; a PNG would only re-encode the same pixels.
export async function renderOcrPageToPpm(args: Parameters<typeof renderPdfPageToPpm>, prepareFallback: () => Promise<IPreparedPopplerPdf>) {
    try {
        await renderPdfPageToPpm(...args);
    } catch (error) {
        const signal = args[7];
        if (
            signal?.aborted ||
            isAbortError(error) ||
            error instanceof RangeError ||
            error instanceof TypeError ||
            getUnprovenNativeTerminationDetail(error) !== undefined
        ) {
            throw error;
        }
        const prepared = await prepareFallback();
        signal?.throwIfAborted();
        if (prepared.pdfPath === args[3]) {
            throw error;
        }
        const fallbackArgs: typeof args = [...args];
        fallbackArgs[3] = prepared.pdfPath;
        await renderPdfPageToPpm(...fallbackArgs);
    }
}

export function createOcrRasterRenderLimits(pageSize: IOcrPageSizeInches, dpi: number): IScanCleanupRasterRenderLimits {
    return {
        expectedWidthPx: Math.max(1, Math.ceil(pageSize.width * dpi)),
        expectedHeightPx: Math.max(1, Math.ceil(pageSize.height * dpi)),
        maxPixels: OCR_MAX_RASTER_PIXELS,
        maxDimensionPx: OCR_MAX_RASTER_DIMENSION_PX,
    };
}

/**
 * How an OCR page renders, as `pdftoppm` switches; null when the page cannot
 * share a batch (unknown or oversized geometry renders and fails alone).
 * Pages with one key render the same pixels alone or in one batch.
 */
export function resolveOcrRasterRenderKey(
    limits: IScanCleanupRasterRenderLimits | undefined,
    dpi: number,
    renderBox?: 'auto' | 'cropbox' | 'mediabox',
) {
    if (
        limits === undefined ||
        limits.scaleToFitPx !== undefined ||
        limits.expectedWidthPx > limits.maxDimensionPx ||
        limits.expectedHeightPx > limits.maxDimensionPx ||
        limits.expectedWidthPx * limits.expectedHeightPx > limits.maxPixels
    ) {
        return null;
    }
    return buildPdftoppmRenderArgs({dpi, renderBox, annotations: OCR_RASTER_ANNOTATIONS}).join(' ');
}

export interface IOcrPageRasterPlan {
    popplerDpi: number;
    limits: IScanCleanupRasterRenderLimits | undefined;
    crop: IPopplerPixelSlice | undefined;
    renderBox: 'cropbox' | 'mediabox' | undefined;
    renderKey: string | null;
    rasterBytes: number;
}

/**
 * Resolves the Poppler render arguments, limits, batch key, and scratch estimate
 * for one OCR page at physical `dpi`. Media slices, oversized pages, and unknown
 * geometry receive a null batch key so they render alone with their exact bounds.
 */
export function planOcrPageRaster(pageSize: IOcrPageSizeInches | undefined, dpi: number): IOcrPageRasterPlan {
    if (pageSize === undefined) {
        return {
            popplerDpi: dpi,
            limits: undefined,
            crop: undefined,
            renderBox: undefined,
            renderKey: null,
            rasterBytes: OCR_UNMEASURED_RASTER_BYTES,
        };
    }
    if (pageSize.geometry !== undefined) {
        const plan = resolvePopplerPageRenderPlan(pageSize.geometry, dpi);
        const limits: IScanCleanupRasterRenderLimits = {
            expectedWidthPx: plan.widthPx,
            expectedHeightPx: plan.heightPx,
            maxPixels: OCR_MAX_RASTER_PIXELS,
            maxDimensionPx: OCR_MAX_RASTER_DIMENSION_PX,
        };
        const rasterBytes = estimateOcrRasterBytes(limits);
        if (plan.kind === 'media-slice' || plan.kind === 'fractional-crop') {
            return {
                popplerDpi: plan.popplerDpi,
                limits,
                crop: plan.kind === 'media-slice' ? plan.slice : plan.fallbackSlice,
                renderBox: 'mediabox',
                renderKey: null,
                rasterBytes,
            };
        }
        const renderBox = plan.kind === 'mediabox' ? 'mediabox' : 'cropbox';
        return {
            popplerDpi: plan.popplerDpi,
            limits,
            crop: undefined,
            renderBox,
            renderKey: resolveOcrRasterRenderKey(limits, plan.popplerDpi, renderBox),
            rasterBytes,
        };
    }
    const popplerDpi = scalePdfDpiForPoppler(dpi, pageSize.userUnit);
    const limits = createOcrRasterRenderLimits(pageSize, dpi);
    return {
        popplerDpi,
        limits,
        crop: undefined,
        renderBox: undefined,
        renderKey: resolveOcrRasterRenderKey(limits, popplerDpi),
        rasterBytes: estimateOcrRasterBytes(limits),
    };
}

/** The bytes of a page's Poppler PPM, for scratch and memory admission. */
export function estimateOcrRasterBytes(limits: Pick<IScanCleanupRasterRenderLimits, 'expectedWidthPx' | 'expectedHeightPx'>) {
    return limits.expectedWidthPx * limits.expectedHeightPx * PPM_RGB_CHANNELS + 64;
}

/**
 * The scratch a page of unknown size may take: the renderer refuses any
 * raster past `OCR_MAX_RASTER_PIXELS`, so no page's PPM is larger.
 */
export const OCR_UNMEASURED_RASTER_BYTES = estimateOcrRasterBytes({expectedWidthPx: OCR_MAX_RASTER_PIXELS, expectedHeightPx: 1});

const renderRasterBatch = createScanCleanupRasterBatchRenderer(runNativeToolCommand, {
    mkdtemp: (prefix) => mkdtemp(prefix),
    open: (path, flags) => open(path, flags),
    readdir: (path, options) => readdir(path, options),
    rename: (oldPath, newPath) => rename(oldPath, newPath),
    rm: (path, options) => rm(path, options),
});

/**
 * Renders consecutive OCR pages in one `pdftoppm` run, with the switches a
 * single-page OCR render uses (annotations included, crop box, no scaling),
 * and checks each page against its own limits. The run holds one broker
 * lease: memory for its largest page, since Poppler rasterizes one page at a
 * time; the caller admits the batch's summed rasters against free scratch.
 */
export async function renderOcrPageBatchToPpm(input: {
    paths: Pick<IOcrPipelinePaths, 'pdftoppmBinary'>;
    log: TWorkerLog;
    sourcePdfPath: string;
    dpi: number;
    renderBox?: 'auto' | 'cropbox' | 'mediabox';
    popplerEnv: NodeJS.ProcessEnv | undefined;
    targets: readonly IScanCleanupRasterBatchTarget[];
    brokerOwnerId: string;
    signal: AbortSignal;
    broker?: JobBroker;
}) {
    const broker = input.broker ?? mainJobBroker;
    const largestPageBytes = Math.max(...input.targets.map((target) => estimateOcrRasterBytes(target.limits)));
    return broker.run(
        {
            ownerId: input.brokerOwnerId,
            kind: 'ocr-raster-batch',
            priority: 'user',
            resources: {
                cpuTokens: Math.min(1, broker.getSnapshot().capacity.cpuTokens),
                estimatedResidentBytes: largestPageBytes + PDFTOPPM_BASE_RESIDENT_BYTES,
                nativeProcesses: 1,
                ioWeight: 1,
            },
            signal: input.signal,
        },
        (brokerRun) =>
            renderRasterBatch({
                dpi: input.dpi,
                ...(input.renderBox === undefined ? {} : {renderBox: input.renderBox}),
                log: input.log,
                pdftoppmBinary: input.paths.pdftoppmBinary,
                signal: input.signal,
                sourcePdfPath: input.sourcePdfPath,
                targets: input.targets,
                annotations: OCR_RASTER_ANNOTATIONS,
                ...(input.popplerEnv === undefined ? {} : {popplerEnv: input.popplerEnv}),
                brokerRun,
            }),
    );
}

export async function preparePdfForPoppler(
    paths: Pick<IOcrPipelinePaths, 'tempDir'>,
    log: TWorkerLog,
    sourcePdfPath: string,
    sessionId: string,
    trackTempFile: (path: string) => string,
    signal?: AbortSignal,
): Promise<IPreparedPopplerPdf> {
    const normalizedPdfPath = trackTempFile(join(paths.tempDir, `${sessionId}-poppler-input.pdf`));

    try {
        await runDesktopQpdfWasm([sourcePdfPath, normalizedPdfPath], {
            commandLabel: 'qpdf(poppler-preflight)',
            allowedExitCodes: [0, 3],
            timeoutMs: QPDF_TIMEOUT_MS,
            ...(signal === undefined ? {} : {signal}),
        });

        const normalizedStat = await stat(normalizedPdfPath);
        if (normalizedStat.size <= 0) {
            throw new Error('qpdf produced an empty normalized PDF');
        }

        log('debug', `Prepared Poppler input via qpdf: ${normalizedPdfPath} (${normalizedStat.size} bytes)`);
        return {
            pdfPath: normalizedPdfPath,
            warnings: [],
        };
    } catch (err) {
        if (getUnprovenNativeTerminationDetail(err) !== undefined) {
            throw err;
        }
        if (signal?.aborted) {
            throw signal.reason instanceof Error ? signal.reason : err;
        }
        const warning = `qpdf preflight failed; falling back to original PDF for Poppler commands: ${getErrorMessage(err)}`;
        log('warn', warning);
        return {
            pdfPath: sourcePdfPath,
            warnings: [warning],
        };
    }
}

/** Max page-number span per `pdfinfo` probe so stdout stays well under the 256 KiB native runner cap. */
const OCR_ROTATION_PROBE_MAX_SPAN = 1_000;

/**
 * Probes Poppler's `pdfinfo` rotation against native page geometry in bounded
 * page-span chunks and stages one `qpdf --rotate` copy when Poppler disagrees
 * (e.g. Real `/Rotate 90.0`). Returns the staged path, or `null` when no
 * rewrite was needed or canonicalization was skipped.
 */
export async function prepareOcrCanonicalRotationPdf(input: {
    paths: Pick<IOcrPipelinePaths, 'pdfinfoBinary' | 'tempDir'>;
    sourcePdfPath: string;
    sessionId: string;
    pageSizes: ReadonlyMap<number, IOcrPageSizeInches>;
    pageNumbers: readonly number[];
    popplerEnv: NodeJS.ProcessEnv | undefined;
    log: TWorkerLog;
    signal: AbortSignal;
}): Promise<string | null> {
    const pdfinfoBinary = input.paths.pdfinfoBinary;
    if (!pdfinfoBinary) {
        return null;
    }
    const pages = input.pageNumbers
        .flatMap((pageNumber) => {
            const geometry = input.pageSizes.get(pageNumber)?.geometry;
            return geometry === undefined ? [] : [{pageNumber, rotation: normalizePopplerPdfInfoRotation(geometry.rotation)}];
        })
        .sort((left, right) => left.pageNumber - right.pageNumber);
    if (pages.length === 0) {
        return null;
    }
    const chunks: Array<typeof pages> = [];
    for (const page of pages) {
        const current = chunks.at(-1);
        if (current !== undefined && page.pageNumber - current[0]!.pageNumber < OCR_ROTATION_PROBE_MAX_SPAN) {
            current.push(page);
        } else {
            chunks.push([page]);
        }
    }
    const stagedPdfPath = join(input.paths.tempDir, `${input.sessionId}-canonical-rotation-${randomUUID()}.pdf`);
    try {
        const mismatches: IPopplerRotationMismatch[] = [];
        for (const chunk of chunks) {
            const firstPage = chunk[0]!.pageNumber;
            const lastPage = chunk.at(-1)!.pageNumber;
            const {stdout} = await runNativeToolCommand(
                pdfinfoBinary,
                ['-f', String(firstPage), '-l', String(lastPage), input.sourcePdfPath],
                {
                    commandLabel: 'pdfinfo(ocr-rotation-probe)',
                    signal: input.signal,
                    ...(input.popplerEnv === undefined ? {} : {env: input.popplerEnv}),
                },
            );
            mismatches.push(...findPopplerRotationMismatches(chunk, parsePopplerPdfInfoRotations(stdout)));
        }
        const rotationArgs = buildQpdfCanonicalRotationArgs(mismatches);
        if (rotationArgs.length === 0) {
            return null;
        }
        await runDesktopQpdfWasm([input.sourcePdfPath, ...rotationArgs, stagedPdfPath], {
            commandLabel: 'qpdf(ocr-canonical-rotation)',
            allowedExitCodes: [0, 3],
            timeoutMs: QPDF_TIMEOUT_MS,
            signal: input.signal,
        });
        return stagedPdfPath;
    } catch (error) {
        if (input.signal.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        await rm(stagedPdfPath, {force: true}).catch(() => undefined);
        input.log('debug', `OCR skipped Poppler rotation canonicalization: ${getErrorMessage(error)}`);
        return null;
    }
}
