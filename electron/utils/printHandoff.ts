import {randomUUID} from 'node:crypto';
import {createAbortError, isAbortError} from '@contracts/isAbortError';
import {isErrnoException} from '@contracts/runtimeGuards';
import {
    PDF_RASTER_LIMIT_PRESETS,
    type IPdfRasterBox,
    type TPdfRasterFailureCode,
    type TPdfRasterQuarterRotation,
} from '@contracts/pdfRasterJob';
import {mainJobBroker, type IJobResourceVector} from '@electron/resources/jobBroker';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {readFileIdentity, type IFileIdentity} from '@electron/utils/fileIdentity';
import {createManagedScratchTempDir, removeManagedScratchTempDir} from '@electron/utils/managedScratchTemp';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {app, BrowserWindow} from 'electron';
import type {WebContentsPrintOptions} from 'electron';
import {copyFile, open, rename, rm, stat, unlink, writeFile} from 'fs/promises';
import {basename, join, parse} from 'path';
import {pathToFileURL} from 'url';
import {sortBy} from 'es-toolkit/array';
import {createLogger} from '@electron/utils/createLogger';
import {onSenderLifetimeEnd} from '@electron/utils/onSenderLifetimeEnd';
import {onWindowClosed} from '@electron/window/onWindowClosed';
import {getErrorMessage} from '@electron/utils/error';
import {createPdfDerivedView, type IPdfDerivedView} from '@electron/pdf/pdfDerivedView';
import {
    estimatePdfRasterPageResources,
    openPdfRasterJob,
    PdfRasterHostError,
    resolvePdfRasterOpenLimits,
    type IPdfRasterJob,
} from '@electron/pdf/pdfRasterHost';
import {runDesktopPageOpsWasm} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {includesAsciiToken} from '@electron/utils/includesAsciiToken';
import {openMacOsPdfPrintDialog} from '@electron/utils/openMacOsPdfPrintDialog';
import {getPrintRuntimePlatform} from '@electron/utils/getPrintRuntimePlatform';
import {runtimeConfig} from '@electron/runtimeConfig';
import {
    runPdfImageCombineHostConvertImageInWorker,
    tryResolvePdfImageCombineHostWasmPath,
} from '@node-runtime/pdfImageCombineHostWasmRunner';
import {waitForBoundedOperation} from '@node-runtime/waitForBoundedOperation';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {readPdfPageSizeChunks, type IPdfPageSize as IPdfSourcePageSize} from '@evb/scan-cleanup/core/pdfPageSizes';
import {resolvePdfRasterDimensions, resolvePopplerPageRenderPlan, type IPopplerPageRenderPlan} from '@pdf-core/popplerPageGeometry';

const logger = createLogger('documents-print');
// Low-end Windows machines can report the PDF plugin as loaded before it has painted.
const PRINT_LOAD_SETTLE_DELAY_MS = 2_000;
const PRINT_SURFACE_PROBE_INTERVAL_MS = 250;
const PRINT_SURFACE_READY_TIMEOUT_MS = 15_000;
const PRINT_PDF_READY_TIMEOUT_MS = 15_000;
const PRINT_SURFACE_PROBE_SIZE_PX = 480;
const PRINT_JOB_RESOURCE_RETENTION_MS = 30_000;
const PRINT_DIALOG_TIMEOUT_MS = 5 * 60 * 1000;
const PRINT_DIALOG_TEST_MODE_PRINT_TO_PDF = 'print-to-pdf';
const PRINT_WINDOW_WIDTH_PX = 1280;
const PRINT_WINDOW_HEIGHT_PX = 1600;
export const PRINT_DJVU_TEMP_PREFIX = 'print-djvu-';
const MAX_PRINT_PDF_DATA_BYTES = 16 * 1024 * 1024;
const PRINT_RASTER_DPI = 180;
const PRINT_RASTER_JPEG_QUALITY = 90;
const PRINT_RASTER_JPEG_WORKER_OVERHEAD_BYTES = 32 * 1024 * 1024;
const PRINT_RASTER_MAX_PAGES = 100;
const PRINT_RASTER_MAX_TOTAL_PIXELS = PDF_RASTER_LIMIT_PRESETS.printRasterFallback.maxJobTotalPixels;
const PRINT_RASTER_RENDER_TIMEOUT_MS = 3 * 60 * 1000;
const PRINT_RASTER_IMAGE_LOAD_TIMEOUT_MS = 30_000;
const BOX_EQUALITY_EPSILON = 1e-4;
const PDF_HEADER_SCAN_BYTES = 1024;
const PDF_EOF_SCAN_BYTES = 1024 * 1024;
const scheduledPrintTempCleanup = new Map<string, ReturnType<typeof setTimeout>>();

const PRINT_PROBE_NON_FATAL_HOST_CODES: ReadonlySet<TPdfRasterFailureCode> = new Set([
    'DIMENSION_MISMATCH',
    'RANGE_LIMIT_EXCEEDED',
    'RASTER_TOO_LARGE',
    'DOCUMENT_OPEN_FAILED',
    'RENDER_FAILED',
    'PAGE_OUT_OF_RANGE',
]);

export type TPrintPdfRasterProbeReason = 'unprovable-user-unit' | 'unprovable-box';
export type TPrintPdfRasterRefusalReason = 'raster-too-large';

export type TPrintPdfRasterPagePlan =
    | {
          kind: 'render';
          pageNumber: number;
          plan: IPopplerPageRenderPlan;
          box: IPdfRasterBox;
          rotation: TPdfRasterQuarterRotation;
          userUnit: number;
          widthPx: number;
          heightPx: number;
          requiresRemoveCrop: boolean;
      }
    | {
          kind: 'probe';
          probeReason: TPrintPdfRasterProbeReason;
          pageNumber: number;
          plan: IPopplerPageRenderPlan;
      }
    | {
          kind: 'refuse';
          refusalReason: TPrintPdfRasterRefusalReason;
          pageNumber: number;
          plan: IPopplerPageRenderPlan;
      };

export interface IPrintPdfResult {
    success: boolean;
    canceled?: boolean;
    error?: string;
}

export interface IPrintWindowContext {
    window?: BrowserWindow | null;
}

interface IPrintHandoffOptions {
    onNativeDialogOpened?: () => void;
    signal?: AbortSignal;
    surface?: 'pdf-plugin' | 'rasterized-html';
}

interface IPrintWebContentsPrivateEvents {
    once: (event: string, listener: (...args: unknown[]) => void) => unknown;
    removeListener: (event: string, listener: (...args: unknown[]) => void) => unknown;
}

interface IPdfPluginReadyWait {
    promise: Promise<void>;
    armTimeout: () => void;
}

interface IPrintCssPageSize {
    width: number;
    height: number;
}

interface IPdfPrintLayout {
    pageCount: number;
    pageSizes: IPrintCssPageSize[];
    renderPlans: IPopplerPageRenderPlan[];
    rasterPlans: TPrintPdfRasterPagePlan[];
}

interface IPrintImagePage {
    pageNumber: number;
    path: string;
}

export function validatePdfBytesForHandoff(data: Uint8Array, label: string) {
    if (!(data instanceof Uint8Array) || data.byteLength === 0) {
        throw new Error(`Invalid ${label} payload`);
    }
    if (data.byteLength > MAX_PRINT_PDF_DATA_BYTES) {
        throw new Error(`${label} payload is too large`);
    }

    const headerEnd = Math.min(data.byteLength, PDF_HEADER_SCAN_BYTES);
    const eofStart = Math.max(0, data.byteLength - PDF_EOF_SCAN_BYTES);
    if (!includesAsciiToken(data, '%PDF-', 0, headerEnd) || !includesAsciiToken(data, '%%EOF', eofStart, data.byteLength)) {
        throw new Error(`${label} payload is not a valid PDF`);
    }
}

export async function assertPdfPathWithinSizeLimit(filePath: string) {
    const fileStat = await stat(filePath);
    if (!fileStat.isFile() || !Number.isSafeInteger(fileStat.size) || fileStat.size <= 0) {
        throw new Error('Invalid PDF path');
    }

    const file = await open(filePath, 'r');
    try {
        const headerAndTail = fileStat.size <= PDF_EOF_SCAN_BYTES ? await readPdfPathRange(file, 0, fileStat.size) : null;
        const header = headerAndTail ?? (await readPdfPathRange(file, 0, PDF_HEADER_SCAN_BYTES));
        const tail =
            headerAndTail ??
            (await readPdfPathRange(file, Math.max(0, fileStat.size - PDF_EOF_SCAN_BYTES), Math.min(fileStat.size, PDF_EOF_SCAN_BYTES)));
        const headerEnd = Math.min(header.byteLength, PDF_HEADER_SCAN_BYTES);
        const eofStart = Math.max(0, tail.byteLength - PDF_EOF_SCAN_BYTES);
        if (!includesAsciiToken(header, '%PDF-', 0, headerEnd) || !includesAsciiToken(tail, '%%EOF', eofStart, tail.byteLength)) {
            throw new Error('Invalid PDF path');
        }
    } finally {
        await file.close();
    }
}

async function readPdfPathRange(file: Awaited<ReturnType<typeof open>>, position: number, length: number) {
    const buffer = Buffer.allocUnsafe(Math.max(0, length));
    let bytesReadTotal = 0;
    while (bytesReadTotal < buffer.byteLength) {
        const result = await file.read(buffer, bytesReadTotal, buffer.byteLength - bytesReadTotal, position + bytesReadTotal);
        if (result.bytesRead === 0) {
            break;
        }
        bytesReadTotal += result.bytesRead;
    }
    return buffer.subarray(0, bytesReadTotal);
}

export function schedulePrintTempCleanup(path: string, delayMs = PRINT_JOB_RESOURCE_RETENTION_MS) {
    const existingTimer = scheduledPrintTempCleanup.get(path);
    if (existingTimer) {
        clearTimeout(existingTimer);
    }

    const timer = setTimeout(() => {
        scheduledPrintTempCleanup.delete(path);
        void unlink(path).catch(() => undefined);
    }, delayMs);
    timer.unref();
    scheduledPrintTempCleanup.set(path, timer);
}

export async function cleanupPrintTempPath(path: string) {
    const existingTimer = scheduledPrintTempCleanup.get(path);
    if (existingTimer) {
        clearTimeout(existingTimer);
        scheduledPrintTempCleanup.delete(path);
    }

    await unlink(path).catch(() => undefined);
}

function sanitizePrintDocumentTitle(title: string) {
    const sanitized = Array.from(title)
        .map((character) => {
            const codePoint = character.codePointAt(0) ?? 0;
            if (codePoint < 32 || character === '/' || character === '\\' || character === ':') {
                return '-';
            }
            return character;
        })
        .join('')
        .trim();
    return sanitized || 'document';
}

function resolvePrintDocumentTitle(filePath: string, fileName?: string) {
    const candidate = typeof fileName === 'string' && fileName.trim() ? fileName.trim() : filePath;
    const candidateBaseName = basename(candidate) || 'document';
    const parsed = parse(candidateBaseName);
    return sanitizePrintDocumentTitle(parsed.name || candidateBaseName || 'document');
}

function createPrintWindow(ownerWindow: BrowserWindow | undefined, documentTitle: string) {
    return new BrowserWindow({
        show: false,
        title: documentTitle,
        autoHideMenuBar: true,
        ...(ownerWindow ? {parent: ownerWindow} : {}),
        width: PRINT_WINDOW_WIDTH_PX,
        height: PRINT_WINDOW_HEIGHT_PX,
        skipTaskbar: true,
        minimizable: false,
        fullscreenable: false,
        paintWhenInitiallyHidden: true,
        backgroundColor: '#ffffff',
        webPreferences: {
            // 'plugins: true' enables Chromium's built-in PDF viewer for native print preview.
            // The window has no preload and no Node API exposure, so this sandbox flip is a
            // pure defense-in-depth tightening; if the Chromium PDF plugin fails to render
            // under the sandbox in this Electron version, revert to sandbox:false.
            sandbox: true,
            contextIsolation: true,
            nodeIntegration: false,
            plugins: true,
            backgroundThrottling: false,
        },
    });
}

function escapeHtml(value: string) {
    return value.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#39;');
}

function hasFinitePositiveBox(
    x: number | undefined,
    y: number | undefined,
    width: number | undefined,
    height: number | undefined,
): boolean {
    return (
        typeof x === 'number' &&
        typeof y === 'number' &&
        typeof width === 'number' &&
        typeof height === 'number' &&
        Number.isFinite(x) &&
        Number.isFinite(y) &&
        Number.isFinite(width) &&
        Number.isFinite(height) &&
        width > 0 &&
        height > 0
    );
}

function isWithinPrintRasterLimits(widthPx: number, heightPx: number) {
    const preset = PDF_RASTER_LIMIT_PRESETS.printRasterFallback;
    const pixels = widthPx * heightPx;
    return (
        Number.isSafeInteger(pixels) &&
        pixels > 0 &&
        widthPx <= preset.maxDimensionPx &&
        heightPx <= preset.maxDimensionPx &&
        pixels <= preset.maxPixels
    );
}

/**
 * Resolves how a desktop print raster fallback page runs on the isolated
 * hidden-renderer PDF.js raster host (`intent: 'print'`, `annotations: 'enable'`)
 * under D26: direct render (optionally via a job-scoped D20 `remove-crop`
 * derived view for off-crop MediaBox pages), bounded `probePage` geometry probe
 * for unprovable UserUnit/box, or pre-handoff refusal when above the Print
 * preset limits (65,535 px edge / 64 MP).
 */
export function planPrintPdfRasterPage(pageSize: IPdfSourcePageSize, dpi = PRINT_RASTER_DPI): TPrintPdfRasterPagePlan {
    const plan = resolvePopplerPageRenderPlan(pageSize, dpi);
    if (typeof pageSize.userUnit !== 'number' || !Number.isFinite(pageSize.userUnit) || pageSize.userUnit <= 0) {
        return {
            kind: 'probe',
            probeReason: 'unprovable-user-unit',
            pageNumber: pageSize.pageNumber,
            plan,
        };
    }
    if (
        !hasFinitePositiveBox(pageSize.xPoints, pageSize.yPoints, pageSize.widthPoints, pageSize.heightPoints) ||
        !Number.isFinite(pageSize.rotation)
    ) {
        return {
            kind: 'probe',
            probeReason: 'unprovable-box',
            pageNumber: pageSize.pageNumber,
            plan,
        };
    }

    const hasMediaBox = hasFinitePositiveBox(
        pageSize.mediaXPoints,
        pageSize.mediaYPoints,
        pageSize.mediaWidthPoints,
        pageSize.mediaHeightPoints,
    );
    const hasCropBox = hasFinitePositiveBox(
        pageSize.cropXPoints,
        pageSize.cropYPoints,
        pageSize.cropWidthPoints,
        pageSize.cropHeightPoints,
    );

    let effectiveBox: IPdfRasterBox;
    if (pageSize.renderBox === 'mediabox') {
        if (!hasMediaBox) {
            return {
                kind: 'probe',
                probeReason: 'unprovable-box',
                pageNumber: pageSize.pageNumber,
                plan,
            };
        }
        effectiveBox = {
            xPoints: pageSize.mediaXPoints!,
            yPoints: pageSize.mediaYPoints!,
            widthPoints: pageSize.mediaWidthPoints!,
            heightPoints: pageSize.mediaHeightPoints!,
        };
    } else if (hasMediaBox) {
        const mx0 = pageSize.mediaXPoints!;
        const my0 = pageSize.mediaYPoints!;
        const mx1 = mx0 + pageSize.mediaWidthPoints!;
        const my1 = my0 + pageSize.mediaHeightPoints!;
        const cx0 = Math.max(mx0, pageSize.xPoints);
        const cy0 = Math.max(my0, pageSize.yPoints);
        const cx1 = Math.min(mx1, pageSize.xPoints + pageSize.widthPoints);
        const cy1 = Math.min(my1, pageSize.yPoints + pageSize.heightPoints);
        if (cx1 <= cx0 + BOX_EQUALITY_EPSILON || cy1 <= cy0 + BOX_EQUALITY_EPSILON) {
            // Disjoint CropBox falls back to MediaBox in both page-ops and PDF.js.
            effectiveBox = {
                xPoints: mx0,
                yPoints: my0,
                widthPoints: pageSize.mediaWidthPoints!,
                heightPoints: pageSize.mediaHeightPoints!,
            };
        } else {
            effectiveBox = {
                xPoints: cx0,
                yPoints: cy0,
                widthPoints: cx1 - cx0,
                heightPoints: cy1 - cy0,
            };
        }
    } else {
        effectiveBox = {
            xPoints: pageSize.xPoints,
            yPoints: pageSize.yPoints,
            widthPoints: pageSize.widthPoints,
            heightPoints: pageSize.heightPoints,
        };
    }

    // PDF.js clips page drawing to CropBox ∩ MediaBox; any request extending outside
    // a valid intersecting CropBox renders through a job-scoped D20 `remove-crop` view.
    let requiresRemoveCrop = false;
    if (hasCropBox) {
        let cropX0 = pageSize.cropXPoints!;
        let cropY0 = pageSize.cropYPoints!;
        let cropX1 = cropX0 + pageSize.cropWidthPoints!;
        let cropY1 = cropY0 + pageSize.cropHeightPoints!;
        let cropIntersectsMedia = true;
        if (hasMediaBox) {
            cropX0 = Math.max(cropX0, pageSize.mediaXPoints!);
            cropY0 = Math.max(cropY0, pageSize.mediaYPoints!);
            cropX1 = Math.min(cropX1, pageSize.mediaXPoints! + pageSize.mediaWidthPoints!);
            cropY1 = Math.min(cropY1, pageSize.mediaYPoints! + pageSize.mediaHeightPoints!);
            cropIntersectsMedia = cropX1 > cropX0 + BOX_EQUALITY_EPSILON && cropY1 > cropY0 + BOX_EQUALITY_EPSILON;
        }
        if (cropIntersectsMedia) {
            const reqX0 = effectiveBox.xPoints;
            const reqY0 = effectiveBox.yPoints;
            const reqX1 = reqX0 + effectiveBox.widthPoints;
            const reqY1 = reqY0 + effectiveBox.heightPoints;
            if (
                reqX0 < cropX0 - BOX_EQUALITY_EPSILON ||
                reqY0 < cropY0 - BOX_EQUALITY_EPSILON ||
                reqX1 > cropX1 + BOX_EQUALITY_EPSILON ||
                reqY1 > cropY1 + BOX_EQUALITY_EPSILON
            ) {
                requiresRemoveCrop = true;
            }
        }
    }

    const hostDimensions = resolvePdfRasterDimensions(
        {
            widthPoints: effectiveBox.widthPoints,
            heightPoints: effectiveBox.heightPoints,
            rotation: plan.rotation,
            userUnit: plan.userUnit,
        },
        dpi,
    );
    if (!isWithinPrintRasterLimits(hostDimensions.widthPx, hostDimensions.heightPx)) {
        return {
            kind: 'refuse',
            refusalReason: 'raster-too-large',
            pageNumber: pageSize.pageNumber,
            plan,
        };
    }

    return {
        kind: 'render',
        pageNumber: pageSize.pageNumber,
        plan,
        box: effectiveBox,
        rotation: plan.rotation,
        userUnit: plan.userUnit,
        widthPx: hostDimensions.widthPx,
        heightPx: hostDimensions.heightPx,
        requiresRemoveCrop,
    };
}

/**
 * Estimates the combined broker resources for a print raster host job while the
 * hidden PDF.js renderer AND the host-I/O Wasm JPEG conversion worker overlap
 * in resident memory (D21 conservative raster host estimate + largest eligible
 * page's 3-channel RGB buffer + Wasm worker overhead).
 */
export function estimatePrintRasterJobResources(
    hostEligiblePages: ReadonlyArray<Pick<Extract<TPrintPdfRasterPagePlan, {kind: 'render'}>, 'widthPx' | 'heightPx'>>,
): IJobResourceVector {
    let maxPagePixels = 0;
    let maxPageRgbBytes = 0;
    for (const page of hostEligiblePages) {
        const pagePixels = page.widthPx * page.heightPx;
        if (Number.isFinite(pagePixels) && pagePixels > maxPagePixels) {
            maxPagePixels = pagePixels;
        }
        const pageRgbBytes = pagePixels * 3;
        if (Number.isFinite(pageRgbBytes) && pageRgbBytes > maxPageRgbBytes) {
            maxPageRgbBytes = pageRgbBytes;
        }
    }
    const rasterResources = estimatePdfRasterPageResources(resolvePdfRasterOpenLimits(PDF_RASTER_LIMIT_PRESETS.printRasterFallback), {
        pagePixels: maxPagePixels,
        hasTransparencyGroup: true,
        inventoryComplete: false,
        largestImagesDecodedBytes: [0, 0],
    });
    const estimatedResidentBytes = rasterResources.estimatedResidentBytes + maxPageRgbBytes + PRINT_RASTER_JPEG_WORKER_OVERHEAD_BYTES;
    return {
        ...rasterResources,
        estimatedResidentBytes,
    };
}

function isPrintProbeNonFatalHostError(error: unknown, signal?: AbortSignal): error is PdfRasterHostError {
    if (signal?.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
        return false;
    }
    return error instanceof PdfRasterHostError && PRINT_PROBE_NON_FATAL_HOST_CODES.has(error.code);
}

function canUsePrintRasterHost() {
    return typeof app?.isReady === 'function' && app.isReady() && tryResolvePdfImageCombineHostWasmPath() !== null;
}

async function readPdfPrintLayout(path: string, workDir: string, signal?: AbortSignal): Promise<IPdfPrintLayout> {
    const pdfPageOpsBinary = resolveNativePageOpsPath();
    if (!pdfPageOpsBinary) {
        throw new Error('evb-pdf-page-ops is unavailable for printable PDF metadata');
    }

    let pageCount: number | null = null;
    const pageSizes: IPrintCssPageSize[] = [];
    const renderPlans: IPopplerPageRenderPlan[] = [];
    const rasterPlans: TPrintPdfRasterPagePlan[] = [];
    for await (const chunk of readPdfPageSizeChunks(path, {
        pdfPageOpsBinary,
        tempDir: workDir,
        nativeMetadataOnly: true,
        ...(signal ? {signal} : {}),
        log: (level, message) => (level === 'error' ? logger.warn(message) : logger[level](message)),
        runPageOps: runDesktopPageOpsWasm,
    })) {
        pageCount = chunk.pageCount;
        if (pageCount > PRINT_RASTER_MAX_PAGES) {
            return {
                pageCount,
                pageSizes: [],
                renderPlans: [],
                rasterPlans: [],
            };
        }
        for (const page of chunk.pages) {
            const rasterPlan = planPrintPdfRasterPage(page, PRINT_RASTER_DPI);
            const plan = rasterPlan.plan;
            pageSizes.push({
                width: plan.widthPts,
                height: plan.heightPts,
            });
            renderPlans.push(plan);
            rasterPlans.push(rasterPlan);
        }
    }

    if (pageCount === null || renderPlans.length !== pageCount) {
        throw new Error('evb-pdf-page-ops did not return printable PDF metadata');
    }

    return {
        pageCount,
        pageSizes,
        renderPlans,
        rasterPlans,
    };
}

async function unlinkStagedPrintPpm(ppmPath: string) {
    try {
        await unlink(ppmPath);
    } catch (error) {
        if (isErrnoException(error) && error.code === 'ENOENT') {
            return;
        }
        throw error;
    }
}

type TResolvedPrintRenderPage = Extract<TPrintPdfRasterPagePlan, {kind: 'render'}>;

type TPrintRasterHostPassOutcome =
    | {status: 'rendered'; pages: IPrintImagePage[]}
    | {status: 'refused'}
    | {status: 'resize'; resolvedPages: TResolvedPrintRenderPage[]; requiredResources: IJobResourceVector};

function sumSafePrintTotalPixels(pages: ReadonlyArray<Pick<TResolvedPrintRenderPage, 'widthPx' | 'heightPx'>>): number | null {
    let totalPixels = 0;
    for (const page of pages) {
        const pagePixels = page.widthPx * page.heightPx;
        if (!isWithinPrintRasterLimits(page.widthPx, page.heightPx) || totalPixels > PRINT_RASTER_MAX_TOTAL_PIXELS - pagePixels) {
            return null;
        }
        totalPixels += pagePixels;
    }
    return totalPixels;
}

async function runPrintRasterHostPass(input: {
    pdfPath: string;
    layout: IPdfPrintLayout;
    plannedPages: readonly TPrintPdfRasterPagePlan[];
    workDir: string;
    expectedSourceWitness: IFileIdentity | null;
    offCropPages: readonly number[];
    leaseResources: IJobResourceVector;
    brokerCapacityBytes: number;
    signal?: AbortSignal;
}): Promise<TPrintRasterHostPassOutcome> {
    const ownerId = `print-raster:${randomUUID()}`;
    return mainJobBroker.run(
        {
            ownerId,
            kind: 'print-raster-host',
            priority: 'user',
            resources: input.leaseResources,
            ...(input.signal ? {signal: input.signal} : {}),
        },
        async (brokerRun): Promise<TPrintRasterHostPassOutcome> => {
            let derivedView: IPdfDerivedView | null = null;
            let hostJob: IPdfRasterJob | null = null;
            let passOutcome: TPrintRasterHostPassOutcome = {status: 'refused'};
            let innerFailure: unknown;
            let hasInnerFailure = false;
            let disposeError: unknown;
            const renderedPages: IPrintImagePage[] = [];
            const hostJobAbortController = input.signal ? new AbortController() : null;
            let convertingStagedPpm = false;
            const forwardInputAbortToHostJob = () => {
                if (hostJobAbortController !== null && !convertingStagedPpm && !hostJobAbortController.signal.aborted) {
                    hostJobAbortController.abort(input.signal?.reason ?? createAbortError('Print handoff canceled'));
                }
            };
            if (input.signal?.aborted) {
                forwardInputAbortToHostJob();
            } else {
                input.signal?.addEventListener('abort', forwardInputAbortToHostJob, {once: true});
            }
            const hostJobSignal = hostJobAbortController?.signal;
            try {
                if (input.offCropPages.length > 0) {
                    derivedView = await createPdfDerivedView({
                        kind: 'remove-crop',
                        sourcePath: input.pdfPath,
                        ...(input.expectedSourceWitness === null ? {} : {sourceWitness: input.expectedSourceWitness}),
                        pages: input.offCropPages,
                        scratchRoot: input.workDir,
                        brokerRun,
                        ownerId,
                        priority: 'user',
                        ...(input.signal ? {signal: input.signal} : {}),
                    });
                }

                hostJob = await openPdfRasterJob({
                    sourcePath: derivedView ? derivedView.path : input.pdfPath,
                    ...(derivedView
                        ? {derivedView}
                        : input.expectedSourceWitness === null
                          ? {}
                          : {expectedSourceWitness: input.expectedSourceWitness}),
                    limitPreset: 'printRasterFallback',
                    maxJobTotalPixels: PRINT_RASTER_MAX_TOTAL_PIXELS,
                    scratchRoot: input.workDir,
                    brokerRun,
                    ownerId,
                    priority: 'user',
                    ...(hostJobSignal ? {signal: hostJobSignal} : {}),
                });

                const resolvedPages: TResolvedPrintRenderPage[] = [];
                let hadProbePages = false;
                for (const planned of input.plannedPages) {
                    throwIfPrintHandoffAborted(input.signal);
                    if (planned.kind === 'refuse') {
                        await hostJob.close({keepStagedOutputs: false, reason: 'Print raster refused before handoff'});
                        hostJob = null;
                        return {status: 'refused'};
                    }
                    if (planned.kind === 'render') {
                        resolvedPages.push(planned);
                        continue;
                    }
                    hadProbePages = true;
                    if (typeof hostJob.probePage !== 'function') {
                        logger.warn('Refusing print raster before handoff: host does not support geometry probing', {
                            pageNumber: planned.pageNumber,
                            probeReason: planned.probeReason,
                        });
                        await hostJob.close({keepStagedOutputs: false, reason: 'Print raster probe unsupported'});
                        hostJob = null;
                        return {status: 'refused'};
                    }
                    let probed;
                    try {
                        probed = await hostJob.probePage({
                            page: planned.pageNumber,
                            timeoutMs: PRINT_RASTER_RENDER_TIMEOUT_MS,
                            ...(hostJobSignal ? {signal: hostJobSignal} : {}),
                        });
                    } catch (probeError) {
                        if (!isPrintProbeNonFatalHostError(probeError, input.signal)) {
                            throw probeError;
                        }
                        logger.warn('Refusing print raster before handoff: geometry probe failed', {
                            pageNumber: planned.pageNumber,
                            code: probeError.code,
                            reason: probeError.message,
                        });
                        await hostJob.close({keepStagedOutputs: false, reason: 'Print raster geometry probe failed'});
                        hostJob = null;
                        return {status: 'refused'};
                    }
                    const xPoints = probed.view[0];
                    const yPoints = probed.view[1];
                    const widthPoints = probed.view[2] - probed.view[0];
                    const heightPoints = probed.view[3] - probed.view[1];
                    if (
                        !hasFinitePositiveBox(xPoints, yPoints, widthPoints, heightPoints) ||
                        !Number.isFinite(probed.userUnit) ||
                        probed.userUnit <= 0
                    ) {
                        logger.warn('Refusing print raster before handoff: probed page geometry remains unprovable', {
                            pageNumber: planned.pageNumber,
                            probeReason: planned.probeReason,
                        });
                        await hostJob.close({keepStagedOutputs: false, reason: 'Print raster geometry unprovable'});
                        hostJob = null;
                        return {status: 'refused'};
                    }
                    const probedDims = resolvePdfRasterDimensions(
                        {
                            widthPoints,
                            heightPoints,
                            rotation: probed.rotate,
                            userUnit: probed.userUnit,
                        },
                        PRINT_RASTER_DPI,
                    );
                    if (!isWithinPrintRasterLimits(probedDims.widthPx, probedDims.heightPx)) {
                        logger.warn('Refusing print raster before handoff: probed page exceeds Print preset limits', {
                            pageNumber: planned.pageNumber,
                            widthPx: probedDims.widthPx,
                            heightPx: probedDims.heightPx,
                        });
                        await hostJob.close({keepStagedOutputs: false, reason: 'Print raster probed page too large'});
                        hostJob = null;
                        return {status: 'refused'};
                    }
                    const swaps = probed.rotate === 90 || probed.rotate === 270;
                    const widthPts = (swaps ? heightPoints : widthPoints) * probed.userUnit;
                    const heightPts = (swaps ? widthPoints : heightPoints) * probed.userUnit;
                    const pageIndex = planned.pageNumber - 1;
                    if (pageIndex >= 0 && pageIndex < input.layout.pageSizes.length) {
                        input.layout.pageSizes[pageIndex] = {width: widthPts, height: heightPts};
                    }
                    resolvedPages.push({
                        kind: 'render',
                        pageNumber: planned.pageNumber,
                        plan: {
                            ...planned.plan,
                            rotation: probed.rotate,
                            userUnit: probed.userUnit,
                            widthPts,
                            heightPts,
                            widthPx: probedDims.widthPx,
                            heightPx: probedDims.heightPx,
                        },
                        box: {xPoints, yPoints, widthPoints, heightPoints},
                        rotation: probed.rotate,
                        userUnit: probed.userUnit,
                        widthPx: probedDims.widthPx,
                        heightPx: probedDims.heightPx,
                        requiresRemoveCrop: false,
                    });
                }

                if (hadProbePages) {
                    if (sumSafePrintTotalPixels(resolvedPages) === null) {
                        logger.warn('Refusing print raster before handoff: probed document exceeds 64 MP job total pixel limit');
                        await hostJob.close({keepStagedOutputs: false, reason: 'Print raster total pixels exceeded after probe'});
                        hostJob = null;
                        return {status: 'refused'};
                    }
                    const requiredResources = estimatePrintRasterJobResources(resolvedPages);
                    if (requiredResources.estimatedResidentBytes > input.brokerCapacityBytes) {
                        logger.warn('Refusing print raster before handoff: probed page exceeds broker memory capacity', {
                            estimatedResidentBytes: requiredResources.estimatedResidentBytes,
                            brokerCapacityBytes: input.brokerCapacityBytes,
                        });
                        await hostJob.close({keepStagedOutputs: false, reason: 'Print raster memory capacity exceeded after probe'});
                        hostJob = null;
                        return {status: 'refused'};
                    }
                    if (requiredResources.estimatedResidentBytes > input.leaseResources.estimatedResidentBytes) {
                        await hostJob.close({keepStagedOutputs: false, reason: 'Resizing print raster broker lease after probe'});
                        hostJob = null;
                        return {status: 'resize', resolvedPages, requiredResources};
                    }
                }

                let retainedJpegBytes = 0;
                for (const entry of resolvedPages) {
                    throwIfPrintHandoffAborted(input.signal);
                    // Print intent with annotations enabled: honors PDF print/NoView/Hidden
                    // annotation flags and print optional-content configuration.
                    const rendered = await hostJob.renderPage({
                        page: entry.pageNumber,
                        box: entry.box,
                        rotation: entry.rotation,
                        userUnit: entry.userUnit,
                        dpi: PRINT_RASTER_DPI,
                        intent: 'print',
                        annotations: 'enable',
                        channels: 3,
                        timeoutMs: PRINT_RASTER_RENDER_TIMEOUT_MS,
                        retainedCallerPagesBytes: retainedJpegBytes,
                        ...(hostJobSignal ? {signal: hostJobSignal} : {}),
                    });
                    const jpegPath = join(input.workDir, `raster-page-${String(entry.pageNumber).padStart(5, '0')}.jpg`);
                    let convertedBytes = 0;
                    let convertFailure: unknown;
                    convertingStagedPpm = true;
                    try {
                        throwIfPrintHandoffAborted(input.signal);
                        const converted = await runPdfImageCombineHostConvertImageInWorker({
                            format: 'jpeg',
                            inputPath: rendered.outputPath,
                            outputPath: jpegPath,
                            dpi: PRINT_RASTER_DPI,
                            jpegQuality: PRINT_RASTER_JPEG_QUALITY,
                            onTerminationProof: brokerRun.onTerminationProof,
                            ...(input.signal ? {signal: input.signal} : {}),
                        });
                        convertedBytes = converted.bytesWritten;
                    } catch (convertError) {
                        convertFailure = convertError;
                        if (getUnprovenNativeTerminationDetail(convertError) === undefined) {
                            await rm(jpegPath, {force: true}).catch(() => undefined);
                        }
                        throw convertError;
                    } finally {
                        convertingStagedPpm = false;
                        // Unlink the temporary P6 PPM immediately after JPEG encoding so at
                        // most one uncompressed page is live on disk at any point. Only ENOENT
                        // is ignored; other unlink failures propagate before starting the next page.
                        if (getUnprovenNativeTerminationDetail(convertFailure) === undefined) {
                            if (convertFailure !== undefined && (input.signal?.aborted || isAbortError(convertFailure))) {
                                await unlink(rendered.outputPath).catch(() => undefined);
                            } else {
                                await unlinkStagedPrintPpm(rendered.outputPath);
                            }
                        }
                    }
                    retainedJpegBytes += convertedBytes;
                    renderedPages.push({
                        pageNumber: entry.pageNumber,
                        path: jpegPath,
                    });
                }

                // Prove K1 renderer OS exit and release the raster broker lease BEFORE print HTML assembly.
                await hostJob.close({
                    keepStagedOutputs: false,
                    reason: 'Print raster pages rendered',
                });
                hostJob = null;
                passOutcome = {status: 'rendered', pages: renderedPages};
            } catch (innerError) {
                innerFailure = innerError;
                hasInnerFailure = true;
                const keepStagedOutputs = getUnprovenNativeTerminationDetail(innerError) !== undefined;
                let closeError: unknown;
                if (hostJob !== null) {
                    try {
                        await hostJob.close({
                            keepStagedOutputs,
                            reason: getErrorMessage(innerError),
                        });
                    } catch (teardownError) {
                        closeError = teardownError;
                    }
                    hostJob = null;
                }
                // K1: Unproven renderer termination takes precedence; never continue or delete scratch.
                if (closeError !== undefined) {
                    innerFailure = closeError;
                }
            } finally {
                input.signal?.removeEventListener('abort', forwardInputAbortToHostJob);
                if (derivedView !== null) {
                    try {
                        await derivedView.dispose();
                    } catch (error) {
                        disposeError = error;
                    }
                    derivedView = null;
                }
            }
            if (disposeError !== undefined && (getUnprovenNativeTerminationDetail(disposeError) !== undefined || !hasInnerFailure)) {
                throw disposeError;
            }
            if (hasInnerFailure) {
                throw innerFailure;
            }
            return passOutcome;
        },
    );
}

async function renderPdfPrintImages(
    pdfPath: string,
    layout: IPdfPrintLayout,
    workDir: string,
    expectedSourceWitness: IFileIdentity | null,
    signal?: AbortSignal,
): Promise<IPrintImagePage[] | null> {
    if (!canUsePrintRasterHost()) {
        return null;
    }

    const brokerCapacityBytes = mainJobBroker.getSnapshot().capacity.estimatedResidentBytes;
    const knownRenderPages: TResolvedPrintRenderPage[] = [];
    const offCropPages: number[] = [];
    for (const planned of layout.rasterPlans) {
        if (planned.kind === 'refuse') {
            return null;
        }
        if (planned.kind === 'render') {
            knownRenderPages.push(planned);
            if (planned.requiresRemoveCrop) {
                offCropPages.push(planned.pageNumber);
            }
        }
    }

    if (sumSafePrintTotalPixels(knownRenderPages) === null) {
        return null;
    }

    const initialResources = estimatePrintRasterJobResources(knownRenderPages);
    if (initialResources.estimatedResidentBytes > brokerCapacityBytes) {
        logger.debug('Refusing print raster before handoff: estimated memory exceeds broker capacity', {
            estimatedResidentBytes: initialResources.estimatedResidentBytes,
            brokerCapacityBytes,
        });
        return null;
    }

    const firstPass = await runPrintRasterHostPass({
        pdfPath,
        layout,
        plannedPages: layout.rasterPlans,
        workDir,
        expectedSourceWitness,
        offCropPages,
        leaseResources: initialResources,
        brokerCapacityBytes,
        ...(signal ? {signal} : {}),
    });
    if (firstPass.status === 'refused') {
        return null;
    }

    const finalPass =
        firstPass.status === 'resize'
            ? await runPrintRasterHostPass({
                  pdfPath,
                  layout,
                  plannedPages: firstPass.resolvedPages,
                  workDir,
                  expectedSourceWitness,
                  offCropPages,
                  leaseResources: firstPass.requiredResources,
                  brokerCapacityBytes,
                  ...(signal ? {signal} : {}),
              })
            : firstPass;
    if (finalPass.status !== 'rendered') {
        return null;
    }

    const sortedPages = sortBy(finalPass.pages, ['pageNumber']);
    if (sortedPages.length !== layout.pageCount) {
        throw new Error(`Expected ${layout.pageCount} printable page image(s), rendered ${sortedPages.length}`);
    }
    for (let index = 0; index < sortedPages.length; index += 1) {
        if (sortedPages[index]?.pageNumber !== index + 1) {
            throw new Error(`Expected printable page image ${index + 1}, got ${String(sortedPages[index]?.pageNumber)}`);
        }
    }

    return sortedPages;
}

function buildRasterPrintHtml(title: string, layout: IPdfPrintLayout, imagePages: IPrintImagePage[]) {
    const escapedTitle = escapeHtml(title);
    const pagesHtml = imagePages
        .map(
            (page, index) => `
        <section class="print-page page-${index + 1}" data-page-number="${index + 1}">
            <img src="${escapeHtml(pathToFileURL(page.path).toString())}" alt="">
        </section>
    `,
        )
        .join('');
    const pageRules = layout.pageSizes
        .map(
            (pageSize, index) => `
        @page page-${index + 1} {
            size: ${Math.max(1, pageSize.width).toFixed(2)}pt ${Math.max(1, pageSize.height).toFixed(2)}pt;
            margin: 0;
        }
    `,
        )
        .join('');

    return `<!doctype html>
<html>
<head>
    <meta charset="utf-8">
    <title>${escapedTitle}</title>
    <style>
        ${pageRules}
        html,
        body {
            margin: 0;
            padding: 0;
            background: #fff;
        }
        .print-page {
            box-sizing: border-box;
            margin: 0;
            overflow: hidden;
            break-after: page;
            page-break-after: always;
            background: #fff;
        }
        ${layout.pageSizes
            .map(
                (pageSize, index) => `
        .page-${index + 1} {
            width: ${Math.max(1, pageSize.width).toFixed(2)}pt;
            height: ${Math.max(1, pageSize.height).toFixed(2)}pt;
            page: page-${index + 1};
        }
        `,
            )
            .join('')}
        .print-page:last-child {
            break-after: auto;
            page-break-after: auto;
        }
        .print-page img {
            display: block;
            width: 100%;
            height: 100%;
            object-fit: contain;
        }
    </style>
</head>
<body>${pagesHtml}</body>
</html>`;
}

async function waitForRasterPrintSurfaceReady(printWindow: BrowserWindow) {
    await waitForBoundedOperation(
        printWindow.webContents.executeJavaScript(
            `
        (() => {
            const waitForImage = (image) => {
                if (image.complete && image.naturalWidth > 0) {
                    return Promise.resolve(true);
                }
                if (typeof image.decode === 'function') {
                    return image.decode().then(() => {
                        if (image.naturalWidth <= 0) {
                            throw new Error('Printable page image decoded without dimensions');
                        }
                        return true;
                    });
                }
                return new Promise((resolve, reject) => {
                    image.addEventListener('load', () => resolve(true), {once: true});
                    image.addEventListener('error', () => reject(new Error('Printable page image failed to load')), {once: true});
                });
            };
            return Promise.all(Array.from(document.images).map(waitForImage)).then(() => true);
        })()
    `,
            true,
        ),
        {
            timeoutMs: PRINT_RASTER_IMAGE_LOAD_TIMEOUT_MS,
            timeoutError: () => new Error('Timed out loading printable page images'),
        },
    );
}

export async function createRasterPrintHtmlPath(path: string, documentTitle: string, signal?: AbortSignal) {
    const scratchRoot = getAppTempDir();
    const workDir = await createManagedScratchTempDir('pdfExport-', scratchRoot);
    try {
        throwIfPrintHandoffAborted(signal);
        const expectedSourceWitness = await readFileIdentity(path);
        throwIfPrintHandoffAborted(signal);
        const layout = await readPdfPrintLayout(path, workDir, signal);
        if (layout.pageCount > PRINT_RASTER_MAX_PAGES) {
            await removeManagedScratchTempDir(workDir, 'pdfExport-', scratchRoot);
            return null;
        }
        const knownRenderPages: TResolvedPrintRenderPage[] = [];
        for (const planned of layout.rasterPlans) {
            if (planned.kind === 'refuse') {
                await removeManagedScratchTempDir(workDir, 'pdfExport-', scratchRoot);
                return null;
            }
            if (planned.kind === 'render') {
                knownRenderPages.push(planned);
            }
        }
        if (sumSafePrintTotalPixels(knownRenderPages) === null) {
            await removeManagedScratchTempDir(workDir, 'pdfExport-', scratchRoot);
            return null;
        }
        throwIfPrintHandoffAborted(signal);
        const imagePages = await renderPdfPrintImages(path, layout, workDir, expectedSourceWitness, signal);
        if (imagePages === null) {
            await removeManagedScratchTempDir(workDir, 'pdfExport-', scratchRoot);
            return null;
        }
        throwIfPrintHandoffAborted(signal);
        const htmlPath = join(workDir, 'print.html');
        await writeFile(htmlPath, buildRasterPrintHtml(documentTitle, layout, imagePages), 'utf8');
        return {
            htmlPath,
            workDir,
        };
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) === undefined) {
            await removeManagedScratchTempDir(workDir, 'pdfExport-', scratchRoot).catch(() => undefined);
        }
        throw error;
    }
}

function throwIfPrintHandoffAborted(signal: AbortSignal | undefined) {
    if (signal?.aborted) {
        throw createAbortError('Print handoff canceled');
    }
}

function lockPrintWindowTitle(printWindow: BrowserWindow, documentTitle: string) {
    printWindow.setTitle(documentTitle);
    const handlePageTitleUpdated = (event: Electron.Event) => {
        event.preventDefault();
        printWindow.setTitle(documentTitle);
    };
    printWindow.webContents.on('page-title-updated', handlePageTitleUpdated);

    return () => {
        printWindow.webContents.removeListener('page-title-updated', handlePageTitleUpdated);
    };
}

function isCapturedPrintSurfaceBitmap(bitmap: Buffer, width: number, height: number) {
    const pixelCount = width * height;
    return Number.isSafeInteger(pixelCount) && pixelCount > 0 && bitmap.byteLength >= pixelCount * 4;
}

function waitForPrintHandoffDelay(delayMs: number, signal?: AbortSignal) {
    return new Promise<void>((resolve, reject) => {
        const timer = setTimeout(finish, delayMs);
        const handleAbort = () => finish(true);
        function finish(aborted = false) {
            clearTimeout(timer);
            signal?.removeEventListener('abort', handleAbort);
            if (aborted) {
                reject(createAbortError('Print handoff canceled'));
                return;
            }
            resolve();
        }
        signal?.addEventListener('abort', handleAbort, {once: true});
        if (signal?.aborted) {
            handleAbort();
        }
    });
}

async function waitForPrintSurfacePainted(printWindow: BrowserWindow, signal?: AbortSignal) {
    const startedAt = Date.now();
    while (Date.now() - startedAt < PRINT_SURFACE_READY_TIMEOUT_MS) {
        throwIfPrintHandoffAborted(signal);
        try {
            const image = await printWindow.webContents.capturePage(
                {
                    x: Math.max(0, Math.floor((PRINT_WINDOW_WIDTH_PX - PRINT_SURFACE_PROBE_SIZE_PX) / 2)),
                    y: Math.max(0, Math.floor((PRINT_WINDOW_HEIGHT_PX - PRINT_SURFACE_PROBE_SIZE_PX) / 2)),
                    width: PRINT_SURFACE_PROBE_SIZE_PX,
                    height: PRINT_SURFACE_PROBE_SIZE_PX,
                },
                {stayHidden: true},
            );
            const size = image.getSize();
            if (isCapturedPrintSurfaceBitmap(image.toBitmap(), size.width, size.height)) {
                return true;
            }
        } catch (error) {
            logger.debug('Print surface paint probe failed', {errorMessage: getErrorMessage(error)});
        }
        await waitForPrintHandoffDelay(PRINT_SURFACE_PROBE_INTERVAL_MS, signal);
    }
    return false;
}

function revealPrintWindowForNativeDialog(printWindow: BrowserWindow, painted: boolean) {
    if (getPrintRuntimePlatform() !== 'darwin' || shouldRunPrintToPdfSmoke()) {
        return;
    }

    if (!painted) {
        logger.warn('Print surface did not paint in time; opening the native dialog with the visible fallback', {
            timeoutMs: PRINT_SURFACE_READY_TIMEOUT_MS,
        });
    }
    // Chromium needs a compositor-visible PDF plugin window on macOS, but the
    // native print sheet does not need its dark backing surface to be visible.
    printWindow.setOpacity(0);
    printWindow.showInactive();
}

function observePrintWindowReady(printWindow: BrowserWindow) {
    const handleReady = () => {
        logger.debug('Print handoff phase: ready-to-show');
    };
    printWindow.once('ready-to-show', handleReady);
    return () => {
        printWindow.removeListener('ready-to-show', handleReady);
    };
}

function waitForPdfPluginReadyToPrint(printWindow: BrowserWindow, signal?: AbortSignal): IPdfPluginReadyWait {
    // `ready-to-show` and `did-finish-load` can precede the PDF plugin's
    // removal of its print restriction. Electron exposes that transition as
    // this internal event for its own PDF printing test, and printing before
    // it fires can produce a structurally valid but empty PDF.
    const webContents = printWindow.webContents as IPrintWebContentsPrivateEvents;
    let armTimeout = () => undefined;
    const promise = new Promise<void>((resolve, reject) => {
        let timeout: ReturnType<typeof setTimeout> | undefined;
        let settled = false;
        let stopSenderLifetime: () => void = () => undefined;
        let disposeClosed: () => void = () => undefined;
        const cleanup = () => {
            if (timeout) {
                clearTimeout(timeout);
            }
            webContents.removeListener('-pdf-ready-to-print', handleReady);
            stopSenderLifetime();
            disposeClosed();
            signal?.removeEventListener('abort', handleAbort);
        };
        const finish = (error?: Error) => {
            if (settled) {
                return;
            }
            settled = true;
            cleanup();
            if (error) {
                reject(error);
                return;
            }
            resolve();
        };
        const handleReady = () => {
            logger.debug('Print handoff phase: pdf-ready-to-print');
            finish();
        };
        const handleClosed = () => {
            logger.debug('Print handoff phase: closed-before-pdf-ready');
            finish(new Error('Print window closed before the PDF viewer became ready'));
        };
        const handleAbort = () => {
            finish(createAbortError('Print handoff canceled'));
        };

        armTimeout = () => {
            if (settled || timeout) {
                return;
            }
            logger.debug('Print handoff phase: pdf-readiness-timeout-armed');
            timeout = setTimeout(() => {
                logger.debug('Print handoff phase: pdf-readiness-timeout');
                finish(new Error(`PDF viewer did not become ready to print within ${PRINT_PDF_READY_TIMEOUT_MS}ms`));
            }, PRINT_PDF_READY_TIMEOUT_MS);
            timeout.unref();
        };

        webContents.once('-pdf-ready-to-print', handleReady);
        stopSenderLifetime = onSenderLifetimeEnd(printWindow.webContents, (end) => {
            if (end === 'destroyed') {
                logger.debug('Print handoff phase: destroyed-before-pdf-ready');
                finish(new Error('Print web contents destroyed before the PDF viewer became ready'));
            } else if (end === 'render-process-gone') {
                logger.debug('Print handoff phase: renderer-gone-before-pdf-ready');
                finish(new Error('Print renderer exited before the PDF viewer became ready'));
            }
        });
        disposeClosed = onWindowClosed(printWindow, handleClosed);
        signal?.addEventListener('abort', handleAbort, {once: true});
        if (signal?.aborted) {
            handleAbort();
        }
    });
    return {
        promise,
        armTimeout,
    };
}

function hideRevealedPrintWindow(printWindow: BrowserWindow) {
    if (getPrintRuntimePlatform() === 'darwin' && !printWindow.isDestroyed()) {
        printWindow.hide();
        printWindow.setOpacity(1);
    }
}

function closePrintWindow(printWindow: BrowserWindow) {
    if (!printWindow.isDestroyed()) {
        printWindow.close();
    }
}

function schedulePrintWindowClose(printWindow: BrowserWindow, delayMs = PRINT_JOB_RESOURCE_RETENTION_MS) {
    const timer = setTimeout(() => {
        closePrintWindow(printWindow);
    }, delayMs);
    timer.unref();
}

/** The test output path appears only complete, so a reader never sees a partial PDF. */
async function publishPrintSmokeOutput(outputPath: string, write: (path: string) => Promise<void>) {
    const tempPath = `${outputPath}.part`;
    try {
        await write(tempPath);
        await rename(tempPath, outputPath);
    } finally {
        await rm(tempPath, {force: true});
    }
}

function shouldRunPrintToPdfSmoke() {
    return runtimeConfig.test.printDialogMode?.trim() === PRINT_DIALOG_TEST_MODE_PRINT_TO_PDF;
}

async function runPrintToPdfSmoke(printWindow: BrowserWindow): Promise<IPrintPdfResult> {
    try {
        const data = await printWindow.webContents.printToPDF({printBackground: true});
        validatePdfBytesForHandoff(data, 'print smoke');
        const outputPath = runtimeConfig.test.printDialogOutputPath?.trim();
        if (outputPath) {
            await publishPrintSmokeOutput(outputPath, (path) => writeFile(path, data));
        }
        return {success: true};
    } catch (error) {
        return {
            success: false,
            error: getErrorMessage(error),
        };
    }
}

async function runPrintPathSmoke(path: string): Promise<IPrintPdfResult> {
    try {
        await assertPdfPathWithinSizeLimit(path);
        const outputPath = runtimeConfig.test.printDialogOutputPath?.trim();
        if (outputPath) {
            await publishPrintSmokeOutput(outputPath, (tempPath) => copyFile(path, tempPath));
        }
        return {success: true};
    } catch (error) {
        return {
            success: false,
            error: getErrorMessage(error),
        };
    }
}

function runNativePrintDialog(
    printWindow: BrowserWindow,
    printOptions: WebContentsPrintOptions = {},
    onNativeDialogOpened?: () => void,
): Promise<IPrintPdfResult> {
    if (shouldRunPrintToPdfSmoke()) {
        return runPrintToPdfSmoke(printWindow);
    }

    return new Promise((resolve) => {
        let settled = false;
        const timeout = setTimeout(() => {
            finish({
                success: false,
                error: `Print dialog timed out after ${PRINT_DIALOG_TIMEOUT_MS}ms`,
            });
        }, PRINT_DIALOG_TIMEOUT_MS);
        timeout.unref();

        const handleClosed = () => {
            finish({
                success: false,
                error: 'Print window closed before the native dialog completed',
            });
        };
        const handleRendererGone = () => {
            finish({
                success: false,
                error: 'Print renderer exited before the native dialog completed',
            });
        };
        let disposeClosed: () => void = () => undefined;
        const cleanup = () => {
            clearTimeout(timeout);
            disposeClosed();
            printWindow.webContents.removeListener('render-process-gone', handleRendererGone);
            printWindow.webContents.removeListener('destroyed', handleClosed);
        };
        function finish(result: IPrintPdfResult) {
            if (settled) {
                return;
            }
            settled = true;
            cleanup();
            resolve(result);
        }

        disposeClosed = onWindowClosed(printWindow, handleClosed);
        printWindow.webContents.once('render-process-gone', handleRendererGone);
        printWindow.webContents.once('destroyed', handleClosed);

        try {
            printWindow.webContents.print(
                {
                    silent: false,
                    printBackground: true,
                    margins: {marginType: 'printableArea'},
                    ...printOptions,
                },
                (success, failureReason) => {
                    if (success) {
                        finish({success: true});
                        return;
                    }

                    const normalizedReason = failureReason.trim();
                    if (normalizedReason.toLowerCase().includes('cancel')) {
                        finish({
                            success: false,
                            canceled: true,
                            ...(normalizedReason ? {error: normalizedReason} : {}),
                        });
                        return;
                    }

                    finish({
                        success: false,
                        error: normalizedReason || 'Print failed',
                    });
                },
            );
            try {
                onNativeDialogOpened?.();
            } catch (error) {
                logger.warn('Failed to report native print dialog handoff', {errorMessage: getErrorMessage(error)});
            }
        } catch (error) {
            finish({
                success: false,
                error: getErrorMessage(error),
            });
        }
    });
}

export async function openNativePrintDialogForPath(
    ownerWindow: BrowserWindow | undefined,
    path: string,
    printOptions: WebContentsPrintOptions = {},
    fileName?: string,
    handoffOptions: IPrintHandoffOptions = {},
): Promise<IPrintPdfResult> {
    if (shouldRunPrintToPdfSmoke()) {
        return runPrintPathSmoke(path);
    }
    if (getPrintRuntimePlatform() === 'darwin' && handoffOptions.surface !== 'rasterized-html') {
        try {
            return await openMacOsPdfPrintDialog(path, handoffOptions);
        } catch (error) {
            if (getUnprovenNativeTerminationDetail(error) === undefined && (isAbortError(error) || handoffOptions.signal?.aborted)) {
                return {
                    success: false,
                    canceled: true,
                    error: 'Print handoff canceled',
                };
            }
            logger.warn('Failed to open macOS PDF print dialog', {errorMessage: getErrorMessage(error)});
            return {
                success: false,
                error: getErrorMessage(error),
            };
        }
    }
    const documentTitle = resolvePrintDocumentTitle(path, fileName);
    const shouldUseRasterSurface = handoffOptions.surface === 'rasterized-html';
    let rasterSurface: Awaited<ReturnType<typeof createRasterPrintHtmlPath>> | null = null;
    const printWindow = createPrintWindow(ownerWindow, documentTitle);
    const releasePrintWindowTitle = lockPrintWindowTitle(printWindow, documentTitle);
    const printWindowLifecycleAbortController = new AbortController();
    const printWindowSignal = handoffOptions.signal
        ? AbortSignal.any([handoffOptions.signal, printWindowLifecycleAbortController.signal])
        : printWindowLifecycleAbortController.signal;
    const releasePrintWindowReadyObserver = !shouldUseRasterSurface ? observePrintWindowReady(printWindow) : null;
    const pdfPluginReady = !shouldUseRasterSurface ? waitForPdfPluginReadyToPrint(printWindow, printWindowSignal) : null;
    if (pdfPluginReady) {
        void pdfPluginReady.promise.catch(() => undefined);
    }
    let shouldRetainPrintWindow = false;
    let closedForAbort = false as boolean;
    const closeForAbort = () => {
        closedForAbort = true;
        closePrintWindow(printWindow);
    };
    handoffOptions.signal?.addEventListener('abort', closeForAbort, {once: true});

    try {
        throwIfPrintHandoffAborted(handoffOptions.signal);
        rasterSurface = shouldUseRasterSurface ? await createRasterPrintHtmlPath(path, documentTitle, handoffOptions.signal) : null;
        throwIfPrintHandoffAborted(handoffOptions.signal);
        if (shouldUseRasterSurface && rasterSurface === null) {
            logger.warn('Raster print surface was refused before native print handoff');
            return {
                success: false,
                error: 'Rasterized print surface is unavailable for this document',
            };
        }
        logger.debug('Print handoff phase: load-start');
        await printWindow.loadURL(rasterSurface ? pathToFileURL(rasterSurface.htmlPath).toString() : pathToFileURL(path).toString());
        logger.debug('Print handoff phase: load-resolved');
        pdfPluginReady?.armTimeout();
        throwIfPrintHandoffAborted(handoffOptions.signal);
        if (rasterSurface) {
            await waitForRasterPrintSurfaceReady(printWindow);
        } else if (pdfPluginReady) {
            await pdfPluginReady.promise;
        }
        throwIfPrintHandoffAborted(handoffOptions.signal);
        const printSurfacePainted =
            rasterSurface || shouldRunPrintToPdfSmoke() || getPrintRuntimePlatform() !== 'darwin'
                ? false
                : await waitForPrintSurfacePainted(printWindow, handoffOptions.signal);
        await waitForPrintHandoffDelay(PRINT_LOAD_SETTLE_DELAY_MS, handoffOptions.signal);
        throwIfPrintHandoffAborted(handoffOptions.signal);
        if (!rasterSurface) {
            revealPrintWindowForNativeDialog(printWindow, printSurfacePainted);
        }
        logger.debug('Print handoff phase: native-print-dispatch');
        const result = await runNativePrintDialog(printWindow, printOptions, handoffOptions.onNativeDialogOpened);
        if (handoffOptions.signal?.aborted) {
            return {
                success: false,
                canceled: true,
                error: 'Print handoff canceled',
            };
        }
        if (result.success) {
            shouldRetainPrintWindow = true;
            if (!rasterSurface) {
                hideRevealedPrintWindow(printWindow);
            }
            schedulePrintWindowClose(printWindow);
        }
        return result;
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) === undefined && (isAbortError(error) || handoffOptions.signal?.aborted)) {
            return {
                success: false,
                canceled: true,
                error: 'Print handoff canceled',
            };
        }
        logger.warn('Failed to open native print dialog', {errorMessage: getErrorMessage(error)});
        return {
            success: false,
            error: error instanceof Error ? getErrorMessage(error) : 'Failed to open native print dialog',
        };
    } finally {
        printWindowLifecycleAbortController.abort();
        handoffOptions.signal?.removeEventListener('abort', closeForAbort);
        releasePrintWindowReadyObserver?.();
        releasePrintWindowTitle();
        if (!shouldRetainPrintWindow && !closedForAbort) {
            closePrintWindow(printWindow);
        }
        if (rasterSurface) {
            scheduleRasterSurfaceCleanup(rasterSurface.workDir);
        }
    }
}

export async function printManagedTempPdfPath(
    context: IPrintWindowContext,
    filePath: string,
    fileName?: string,
    handoffOptions: IPrintHandoffOptions = {},
): Promise<IPrintPdfResult> {
    const ownerWindow = context.window ?? undefined;
    let shouldRetainTempPdf = false;
    try {
        await assertPdfPathWithinSizeLimit(filePath);
        const result = await openNativePrintDialogForPath(ownerWindow, filePath, {}, fileName, handoffOptions);
        if (result.success) {
            shouldRetainTempPdf = true;
            schedulePrintTempCleanup(filePath);
        }
        return result;
    } finally {
        if (!shouldRetainTempPdf) {
            await cleanupPrintTempPath(filePath);
        }
    }
}

function scheduleRasterSurfaceCleanup(path: string, delayMs = PRINT_JOB_RESOURCE_RETENTION_MS) {
    const timer = setTimeout(() => {
        void removeManagedScratchTempDir(path, 'pdfExport-', getAppTempDir()).catch(() => undefined);
    }, delayMs);
    timer.unref();
}
