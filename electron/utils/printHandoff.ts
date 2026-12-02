import {createAbortError, isAbortError} from '@contracts/isAbortError';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {createManagedScratchTempDir, removeManagedScratchTempDir} from '@electron/utils/managedScratchTemp';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {BrowserWindow} from 'electron';
import type {WebContentsPrintOptions} from 'electron';
import {copyFile, readdir, open, rename, rm, stat, unlink, writeFile} from 'fs/promises';
import {basename, join, parse} from 'path';
import {pathToFileURL} from 'url';
import {sortBy} from 'es-toolkit/array';
import {createLogger} from '@electron/utils/createLogger';
import {onSenderLifetimeEnd} from '@electron/utils/onSenderLifetimeEnd';
import {onWindowClosed} from '@electron/window/onWindowClosed';
import {getErrorMessage} from '@electron/utils/error';
import {getPdfNativeToolPaths} from '@electron/pdf/nativeToolPaths';
import {buildPopplerEnv} from '@electron/native-tools/buildPopplerEnv';
import {runDesktopQpdfWasm} from '@electron/native-tools/qpdfWasmWorkerClient';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {includesAsciiToken} from '@electron/utils/includesAsciiToken';
import {openMacOsPdfPrintDialog} from '@electron/utils/openMacOsPdfPrintDialog';
import {getPrintRuntimePlatform} from '@electron/utils/getPrintRuntimePlatform';
import {runtimeConfig} from '@electron/runtimeConfig';
import {waitForBoundedOperation} from '@node-runtime/waitForBoundedOperation';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {readPdfPageSizeChunks} from '@evb/scan-cleanup/core/pdfPageSizes';
import {
    buildCanonicalCropSaveMutationsPayload,
    buildPopplerPageRenderArgs,
    groupConsecutivePopplerRenderPlans,
    resolvePopplerCanonicalRotationArgs,
    resolvePopplerPageRenderPlan,
    type IPopplerPageRenderPlan,
} from '@pdf-core/popplerPageGeometry';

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
const PRINT_RASTER_CHUNK_PAGES = 50;
const PRINT_RASTER_MAX_PAGES = 100;
const PRINT_RASTER_MAX_TOTAL_PIXELS = 64_000_000;
const PRINT_RASTER_RENDER_TIMEOUT_MS = 3 * 60 * 1000;
const PRINT_RASTER_IMAGE_LOAD_TIMEOUT_MS = 30_000;
const PRINT_RASTER_STAGED_CROP_MODIFIED_AT = 'D:20260101000000Z';
const PDF_HEADER_SCAN_BYTES = 1024;
const PDF_EOF_SCAN_BYTES = 1024 * 1024;
const scheduledPrintTempCleanup = new Map<string, ReturnType<typeof setTimeout>>();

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

interface IPdfPageSize {
    width: number;
    height: number;
}

interface IPdfPrintLayout {
    pageCount: number;
    pageSizes: IPdfPageSize[];
    renderPlans: IPopplerPageRenderPlan[];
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

async function readPdfPrintLayout(path: string, workDir: string, signal?: AbortSignal): Promise<IPdfPrintLayout> {
    const pdfPageOpsBinary = resolveNativePageOpsPath();
    if (!pdfPageOpsBinary) {
        throw new Error('evb-pdf-page-ops is unavailable for printable PDF metadata');
    }

    let pageCount: number | null = null;
    const pageSizes: IPdfPageSize[] = [];
    const renderPlans: IPopplerPageRenderPlan[] = [];
    for await (const chunk of readPdfPageSizeChunks(path, {
        pdfPageOpsBinary,
        tempDir: workDir,
        nativeMetadataOnly: true,
        ...(signal ? {signal} : {}),
        log: (level, message) => (level === 'error' ? logger.warn(message) : logger[level](message)),
        runCommand: runNativeToolCommand,
    })) {
        pageCount = chunk.pageCount;
        if (pageCount > PRINT_RASTER_MAX_PAGES) {
            return {
                pageCount,
                pageSizes: [],
                renderPlans: [],
            };
        }
        for (const page of chunk.pages) {
            const plan = resolvePopplerPageRenderPlan(page, PRINT_RASTER_DPI);
            pageSizes.push({
                width: plan.widthPts,
                height: plan.heightPts,
            });
            renderPlans.push(plan);
        }
    }

    if (pageCount === null || renderPlans.length !== pageCount) {
        throw new Error('evb-pdf-page-ops did not return printable PDF metadata');
    }

    return {
        pageCount,
        pageSizes,
        renderPlans,
    };
}

async function tryStageCanonicalRotationPdf(
    pdfPath: string,
    workDir: string,
    plannedPages: ReadonlyArray<{pageNumber: number; plan: IPopplerPageRenderPlan}>,
    pdfinfoBinary: string,
    popplerEnv: NodeJS.ProcessEnv | undefined,
    signal?: AbortSignal,
): Promise<string | null> {
    const stagedPdfPath = join(workDir, 'canonical-rotation-input.pdf');
    try {
        const rotationArgs = await resolvePopplerCanonicalRotationArgs(
            plannedPages.map(({pageNumber, plan}) => ({
                pageNumber,
                rotation: plan.rotation,
            })),
            async (firstPage, lastPage) => {
                const {stdout} = await runNativeToolCommand(pdfinfoBinary, ['-f', String(firstPage), '-l', String(lastPage), pdfPath], {
                    timeoutMs: PRINT_RASTER_RENDER_TIMEOUT_MS,
                    commandLabel: 'pdfinfo(print-rotation-probe)',
                    ...(popplerEnv === undefined ? {} : {env: popplerEnv}),
                    ...(signal ? {signal} : {}),
                });
                return stdout;
            },
        );
        if (rotationArgs.length === 0) {
            return null;
        }
        await runDesktopQpdfWasm([pdfPath, ...rotationArgs, stagedPdfPath], {
            timeoutMs: PRINT_RASTER_RENDER_TIMEOUT_MS,
            allowedExitCodes: [0, 3],
            commandLabel: 'qpdf(print-canonical-rotation)',
            ...(signal ? {signal} : {}),
        });
        return stagedPdfPath;
    } catch (error) {
        if (signal?.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        logger.debug(`Could not stage canonical rotation PDF for print raster: ${getErrorMessage(error)}`);
        await rm(stagedPdfPath, {force: true}).catch(() => undefined);
        return null;
    }
}

async function tryStageCanonicalCropPdf(
    pdfPath: string,
    workDir: string,
    fractionalPages: ReadonlyArray<{pageNumber: number; plan: IPopplerPageRenderPlan}>,
    signal?: AbortSignal,
): Promise<string | null> {
    if (fractionalPages.length === 0) {
        return null;
    }
    const pdfPageOpsBinary = resolveNativePageOpsPath();
    if (!pdfPageOpsBinary) {
        return null;
    }
    const mutationsPath = join(workDir, 'canonical-crop-mutations.json');
    const stagedPdfPath = join(workDir, 'canonical-crop-input.pdf');
    await writeFile(
        mutationsPath,
        JSON.stringify(
            buildCanonicalCropSaveMutationsPayload(
                fractionalPages.map(({pageNumber, plan}) => ({
                    pageNumber,
                    cropMargins: plan.cropMargins!,
                })),
            ),
        ),
        'utf8',
    );
    try {
        await runNativeToolCommand(
            pdfPageOpsBinary,
            [
                'save-mutations',
                '--input',
                pdfPath,
                '--output',
                stagedPdfPath,
                '--mutations-file',
                mutationsPath,
                '--modified-at',
                PRINT_RASTER_STAGED_CROP_MODIFIED_AT,
                '--append',
            ],
            {
                timeoutMs: PRINT_RASTER_RENDER_TIMEOUT_MS,
                commandLabel: 'evb-pdf-page-ops(print-canonical-crop)',
                ...(signal ? {signal} : {}),
            },
        );
        return stagedPdfPath;
    } catch (error) {
        if (signal?.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        logger.debug(`Could not stage contained CropBox PDF for print raster; using media slice fallback: ${getErrorMessage(error)}`);
        await rm(stagedPdfPath, {force: true}).catch(() => undefined);
        return null;
    } finally {
        await rm(mutationsPath, {force: true}).catch(() => undefined);
    }
}

function parseRenderedImagePageNumber(fileName: string) {
    const match = fileName.match(/-(\d+)\.(?:jpe?g)$/iu);
    if (!match) {
        return Number.POSITIVE_INFINITY;
    }
    return Number.parseInt(match[1] ?? '', 10);
}

function isRenderedPrintImage(fileName: string, prefixBaseName: string) {
    return fileName.startsWith(`${prefixBaseName}-`) && /\.(?:jpe?g)$/iu.test(fileName);
}

async function renderPdfPrintImages(pdfPath: string, layout: IPdfPrintLayout, workDir: string, signal?: AbortSignal) {
    const paths = getPdfNativeToolPaths();
    const popplerEnv = buildPopplerEnv(paths);
    const renderedPages: IPrintImagePage[] = [];
    const plannedPages = layout.renderPlans.map((plan, index) => ({pageNumber: index + 1, plan}));
    const stagedRotationPdfPath = await tryStageCanonicalRotationPdf(pdfPath, workDir, plannedPages, paths.pdfinfo, popplerEnv, signal);
    const effectivePdfPath = stagedRotationPdfPath ?? pdfPath;
    const fractionalPages = plannedPages.filter(({plan}) => plan.kind === 'fractional-crop');
    const stagedCropPdfPath = await tryStageCanonicalCropPdf(effectivePdfPath, workDir, fractionalPages, signal);

    const batches = groupConsecutivePopplerRenderPlans(
        layout.renderPlans.map((plan, index) => {
            const useStagedCropBox = plan.kind === 'fractional-crop' && stagedCropPdfPath !== null;
            const sourcePath = useStagedCropBox ? stagedCropPdfPath : effectivePdfPath;
            const renderArgs = buildPopplerPageRenderArgs(plan, {useStagedCropBox});
            return {
                pageNumber: index + 1,
                batchKey: `${sourcePath}\u0000${renderArgs.join('\u0000')}`,
                page: {
                    sourcePath,
                    renderArgs,
                },
            };
        }),
        PRINT_RASTER_CHUNK_PAGES,
    );

    for (const batch of batches) {
        throwIfPrintHandoffAborted(signal);
        const firstPage = batch[0]!.pageNumber;
        const lastPage = batch.at(-1)!.pageNumber;
        const {sourcePath, renderArgs} = batch[0]!.page;
        const prefixBaseName = `page-${String(firstPage).padStart(5, '0')}`;
        const prefix = join(workDir, prefixBaseName);
        const commandOptions: Parameters<typeof runNativeToolCommand>[2] = {
            timeoutMs: PRINT_RASTER_RENDER_TIMEOUT_MS,
            commandLabel: 'pdftoppm(print-raster)',
            ...(signal ? {signal} : {}),
        };
        if (popplerEnv !== undefined) {
            commandOptions.env = popplerEnv;
        }

        await runNativeToolCommand(
            paths.pdftoppm,
            [...renderArgs, '-jpeg', '-f', String(firstPage), '-l', String(lastPage), sourcePath, prefix],
            commandOptions,
        );
        throwIfPrintHandoffAborted(signal);

        const fileNames = await readdir(workDir);
        renderedPages.push(
            ...sortBy(
                fileNames
                    .filter((fileName) => isRenderedPrintImage(fileName, prefixBaseName))
                    .map((fileName) => ({
                        pageNumber: parseRenderedImagePageNumber(fileName),
                        path: join(workDir, fileName),
                    })),
                ['pageNumber'],
            ),
        );
    }

    if (renderedPages.length !== layout.pageCount) {
        throw new Error(`Expected ${layout.pageCount} printable page image(s), rendered ${renderedPages.length}`);
    }

    return sortBy(renderedPages, ['pageNumber']);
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
        const layout = await readPdfPrintLayout(path, workDir, signal);
        if (layout.pageCount > PRINT_RASTER_MAX_PAGES) {
            await removeManagedScratchTempDir(workDir, 'pdfExport-', scratchRoot);
            return null;
        }
        let totalPixels = 0;
        for (const plan of layout.renderPlans) {
            const pagePixels = plan.widthPx * plan.heightPx;
            if (!Number.isSafeInteger(pagePixels) || pagePixels <= 0 || totalPixels > PRINT_RASTER_MAX_TOTAL_PIXELS - pagePixels) {
                await removeManagedScratchTempDir(workDir, 'pdfExport-', scratchRoot);
                return null;
            }
            totalPixels += pagePixels;
        }
        throwIfPrintHandoffAborted(signal);
        const imagePages = await renderPdfPrintImages(path, layout, workDir, signal);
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
            logger.debug(`Print surface paint probe failed: ${getErrorMessage(error)}`);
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
        logger.warn(
            `Print surface did not paint within ${PRINT_SURFACE_READY_TIMEOUT_MS}ms; opening the native dialog with the visible fallback`,
        );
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
                logger.warn(`Failed to report native print dialog handoff: ${getErrorMessage(error)}`);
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
            if (isAbortError(error) || handoffOptions.signal?.aborted) {
                return {
                    success: false,
                    canceled: true,
                    error: 'Print handoff canceled',
                };
            }
            logger.warn(`Failed to open macOS PDF print dialog: ${getErrorMessage(error)}`);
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
        if (isAbortError(error) || handoffOptions.signal?.aborted) {
            return {
                success: false,
                canceled: true,
                error: 'Print handoff canceled',
            };
        }
        logger.warn(`Failed to open native print dialog: ${getErrorMessage(error)}`);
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
