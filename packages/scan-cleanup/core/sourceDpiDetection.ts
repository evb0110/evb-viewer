import {existsSync} from 'node:fs';
import {dirname, join, resolve as resolvePath} from 'node:path';
import {fileURLToPath} from 'node:url';
import type {
    IDetectedPageRaster,
    ISourceDpiDetectionResult,
    IScanCleanupPageRasterSource,
    TScanCleanupDetectSourceDpi,
    TScanCleanupLog,
    TScanCleanupRunCommand,
    IScanCleanupRunCommandOptions,
} from '@evb/scan-cleanup/core/types';
import {getUnprovenNativeTerminationDetail} from '@contracts/nativeErrors';
import {isRecord} from '@contracts/runtimeGuards';
import {isScanCleanupCompactLayeredRaster} from '@evb/scan-cleanup/core/types';
import {SCAN_CLEANUP_STREAMING_BATCH_PAGES} from '@evb/scan-cleanup/core/pageBatches';
import {
    reduceScanCleanupRasterRows,
    toScanCleanupPageRasterSource,
    type IScanCleanupRasterRow,
} from '@evb/scan-cleanup/core/sourceRasterFacts';

export type TSourceDpiLog = (level: 'debug' | 'warn' | 'error', message: string) => void;
export type {IDetectedPageRaster, ISourceDpiDetectionResult} from '@evb/scan-cleanup/core/types';
export {detectSourceDpiFromPageSizes, resolveSourceDpi} from '@evb/scan-cleanup/core/types';

export interface IInspectedScanCleanupRasterUse {
    kind: 'image' | 'stencil' | 'mask' | 'smask';
    widthPx: number;
    heightPx: number;
    bitsPerComponent: number;
    objectNumber: number;
    generationNumber: number;
    actualObjectNumber: number;
    actualGenerationNumber: number;
    imageOrdinal: number;
    xPpi: number;
    yPpi: number;
    filters: string[];
    encoding: string;
    decodePolarity?: 'default' | 'inverted' | 'other';
    hasJbig2Globals: boolean;
    hasDecodeParms: boolean;
    streamLength?: number;
    placement: [number, number, number, number, number, number];
}

export interface IInspectedScanCleanupPage {
    pageNumber: number;
    userUnit?: number;
    rasterUses: IInspectedScanCleanupRasterUse[];
    rasterInventoryComplete: boolean;
    rasterInventoryIncompleteReason?: string;
    hasAnnotations: boolean;
}

export interface IInspectedScanCleanupDocument {
    pageCount: number;
    pages: IInspectedScanCleanupPage[];
}

export interface IDetectSourceDpiOptions {
    /**
     * Explicit `evb-pdf-page-ops.wasm` path for I1 range-backed inspection.
     * Pass `null` to disable I1 inspection (returns an incomplete empty result).
     */
    pdfPageOpsBinary?: string | null;
}

const PDF_PAGE_OPS_WASM_FILE_NAME = 'evb-pdf-page-ops.wasm';
const PAGE_OPS_INSPECT_WINDOW_PAGES = 256;
const PAGE_OPS_INSPECT_TIMEOUT_MS = 2 * 60 * 1000;
const PAGE_OPS_INSPECT_MAX_STDOUT_BYTES = 32 * 1024 * 1024;
let nextInspectSessionId = 0;

function allocateInspectSessionId() {
    nextInspectSessionId = (nextInspectSessionId % 0x7fff_ffff) + 1;
    return nextInspectSessionId;
}

const incompletePagesByResult = new WeakMap<object, readonly number[]>();

export function getIncompleteRasterInventoryPages(result: object): readonly number[] | undefined {
    return incompletePagesByResult.get(result);
}

export function resolveDefaultPdfPageOpsWasmPath(): string | undefined {
    const override = process.env.EVB_PDF_PAGE_OPS_PATH?.trim();
    if (override) {
        const resolved = resolvePath(override);
        if (existsSync(resolved)) {
            return resolved;
        }
    }
    const currentDir = dirname(fileURLToPath(import.meta.url));
    const isPackaged = currentDir.includes('app.asar');
    if (isPackaged) {
        const resourcesPath = (process as NodeJS.Process & {resourcesPath?: string}).resourcesPath;
        const packagedCandidates = [
            ...(resourcesPath
                ? [
                      join(resourcesPath, 'app.asar.unpacked', 'nuxt-output', 'public', 'wasm', PDF_PAGE_OPS_WASM_FILE_NAME),
                      join(resourcesPath, 'app.asar', 'nuxt-output', 'public', 'wasm', PDF_PAGE_OPS_WASM_FILE_NAME),
                  ]
                : []),
            join(currentDir, '..', 'nuxt-output', 'public', 'wasm', PDF_PAGE_OPS_WASM_FILE_NAME),
        ];
        return packagedCandidates.find((candidate) => existsSync(candidate));
    }
    const devCandidates = [
        join(currentDir, '..', '..', '..', 'public', 'wasm', PDF_PAGE_OPS_WASM_FILE_NAME),
        join(currentDir, '..', '..', 'public', 'wasm', PDF_PAGE_OPS_WASM_FILE_NAME),
        join(process.cwd(), 'public', 'wasm', PDF_PAGE_OPS_WASM_FILE_NAME),
    ];
    return devCandidates.find((candidate) => existsSync(candidate));
}

function isSafeNonNegativeInt(value: unknown): value is number {
    return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
}

function isRasterUseKind(value: unknown): value is IInspectedScanCleanupRasterUse['kind'] {
    return value === 'image' || value === 'stencil' || value === 'mask' || value === 'smask';
}

export function decodeInspectedScanCleanupDocument(raw: unknown): IInspectedScanCleanupDocument {
    if (!isRecord(raw) || !isSafeNonNegativeInt(raw.pageCount) || !Array.isArray(raw.pages)) {
        throw new Error('evb-pdf-page-ops returned malformed scan-cleanup inspection JSON');
    }
    const pages: IInspectedScanCleanupPage[] = [];
    for (const entry of raw.pages) {
        if (
            !isRecord(entry) ||
            !isSafeNonNegativeInt(entry.pageNumber) ||
            entry.pageNumber <= 0 ||
            !Array.isArray(entry.rasterUses) ||
            typeof entry.rasterInventoryComplete !== 'boolean' ||
            typeof entry.hasAnnotations !== 'boolean'
        ) {
            throw new Error('evb-pdf-page-ops returned a malformed scan-cleanup inspected page record');
        }
        const rasterUses: IInspectedScanCleanupRasterUse[] = [];
        for (const item of entry.rasterUses) {
            if (
                !isRecord(item) ||
                !isRasterUseKind(item.kind) ||
                !isSafeNonNegativeInt(item.widthPx) ||
                !isSafeNonNegativeInt(item.heightPx) ||
                !isSafeNonNegativeInt(item.bitsPerComponent) ||
                !isSafeNonNegativeInt(item.objectNumber) ||
                !isSafeNonNegativeInt(item.xPpi) ||
                !isSafeNonNegativeInt(item.yPpi)
            ) {
                throw new Error('evb-pdf-page-ops returned a malformed raster occurrence record');
            }
            const placementRaw = item.placement;
            const placement: [number, number, number, number, number, number] =
                Array.isArray(placementRaw) &&
                placementRaw.length === 6 &&
                placementRaw.every((v) => typeof v === 'number' && Number.isFinite(v))
                    ? [
                          placementRaw[0] as number,
                          placementRaw[1] as number,
                          placementRaw[2] as number,
                          placementRaw[3] as number,
                          placementRaw[4] as number,
                          placementRaw[5] as number,
                      ]
                    : [1, 0, 0, 1, 0, 0];
            const filters =
                Array.isArray(item.filters) && item.filters.every((filter) => typeof filter === 'string') ? (item.filters as string[]) : [];
            const decodePolarity =
                item.decodePolarity === 'default' || item.decodePolarity === 'inverted' || item.decodePolarity === 'other'
                    ? item.decodePolarity
                    : undefined;
            rasterUses.push({
                kind: item.kind,
                widthPx: item.widthPx,
                heightPx: item.heightPx,
                bitsPerComponent: item.bitsPerComponent,
                objectNumber: item.objectNumber,
                generationNumber: isSafeNonNegativeInt(item.generationNumber) ? item.generationNumber : 0,
                actualObjectNumber: isSafeNonNegativeInt(item.actualObjectNumber) ? item.actualObjectNumber : item.objectNumber,
                actualGenerationNumber: isSafeNonNegativeInt(item.actualGenerationNumber) ? item.actualGenerationNumber : 0,
                imageOrdinal: isSafeNonNegativeInt(item.imageOrdinal) ? item.imageOrdinal : rasterUses.length,
                xPpi: item.xPpi,
                yPpi: item.yPpi,
                filters,
                encoding: typeof item.encoding === 'string' ? item.encoding : 'unknown',
                ...(decodePolarity === undefined ? {} : {decodePolarity}),
                hasJbig2Globals: item.hasJbig2Globals === true,
                hasDecodeParms: item.hasDecodeParms === true,
                ...(isSafeNonNegativeInt(item.streamLength) ? {streamLength: item.streamLength} : {}),
                placement,
            });
        }
        pages.push({
            pageNumber: entry.pageNumber,
            ...(typeof entry.userUnit === 'number' && Number.isFinite(entry.userUnit) ? {userUnit: entry.userUnit} : {}),
            rasterUses,
            rasterInventoryComplete: entry.rasterInventoryComplete,
            ...(typeof entry.rasterInventoryIncompleteReason === 'string'
                ? {rasterInventoryIncompleteReason: entry.rasterInventoryIncompleteReason}
                : {}),
            hasAnnotations: entry.hasAnnotations,
        });
    }
    return {
        pageCount: raw.pageCount,
        pages,
    };
}

function getUniqueValidPages(pages: readonly number[] | undefined) {
    return Array.from(new Set((pages ?? []).filter((pageNumber) => Number.isSafeInteger(pageNumber) && pageNumber > 0))).sort(
        (a, b) => a - b,
    );
}

/** Shared bounded raster facts for detection and conversion. */
export function createScanCleanupPageRasterSource({
    pdfPath,
    pdfPageOpsBinary,
    detectSourceDpi,
    log,
    signal,
    documentPageCount,
}: {
    pdfPath: string;
    pdfPageOpsBinary?: string | null | undefined;
    detectSourceDpi: TScanCleanupDetectSourceDpi;
    log: TScanCleanupLog;
    signal: AbortSignal;
    documentPageCount: number;
}): IScanCleanupPageRasterSource {
    const cache = new Map<number, Promise<IDetectedPageRaster | undefined>>();
    const resolvedPageOpsWasmPath =
        pdfPageOpsBinary === null ? undefined : pdfPageOpsBinary !== undefined ? pdfPageOpsBinary : resolveDefaultPdfPageOpsWasmPath();
    const canProbe = resolvedPageOpsWasmPath !== undefined;
    let compactLayeredPageCount = 0;
    let nextExpectedPageNumber = 1;
    let rasterProbeFailed = false;
    let documentDpi: number | null = null;
    const recordPageRaster = (pageNumber: number, raster: IDetectedPageRaster | undefined) => {
        // Full conversion probes pages in document order. A later child repeats
        // the same pages after the parent's canvas pass, so a scalar high-water
        // mark counts each page once without a document-sized Set or Map. Any
        // other order is refused rather than turning the budget into an
        // unverified partial count.
        if (pageNumber < nextExpectedPageNumber) {
            return raster;
        }
        if (pageNumber !== nextExpectedPageNumber) {
            rasterProbeFailed = true;
            return raster;
        }
        nextExpectedPageNumber += 1;
        if (isScanCleanupCompactLayeredRaster(raster)) {
            compactLayeredPageCount += 1;
        }
        return raster;
    };
    // A miss probes the window of pages that follows it in one bounded request.
    const probeFrom = (firstPageNumber: number) => {
        const pageNumbers = [firstPageNumber];
        for (
            let pageNumber = firstPageNumber + 1;
            pageNumber <= documentPageCount && pageNumbers.length < SCAN_CLEANUP_STREAMING_BATCH_PAGES;
            pageNumber += 1
        ) {
            pageNumbers.push(pageNumber);
        }
        const probed = (async () => {
            signal.throwIfAborted();
            const rasters = new Map<number, IDetectedPageRaster | undefined>();
            if (!canProbe) {
                rasterProbeFailed = true;
            } else {
                const result = await detectSourceDpi(
                    pdfPath,
                    log,
                    signal,
                    pageNumbers,
                    undefined,
                    undefined,
                    resolvedPageOpsWasmPath === undefined ? undefined : {pdfPageOpsBinary: resolvedPageOpsWasmPath},
                );
                if (
                    (incompletePagesByResult.get(result)?.length ?? 0) > 0 ||
                    (result.encryptedOutcome !== undefined &&
                        result.encryptedOutcome.kind !== 'plain' &&
                        result.encryptedOutcome.kind !== 'decrypted')
                ) {
                    rasterProbeFailed = true;
                }
                documentDpi = Math.max(documentDpi ?? 0, result.documentDpi ?? 0) || null;
                for (const pageNumber of pageNumbers) {
                    rasters.set(pageNumber, await result.getPageRaster(pageNumber));
                }
            }
            for (const pageNumber of pageNumbers) {
                recordPageRaster(pageNumber, rasters.get(pageNumber));
            }
            return rasters;
        })();
        // Re-inserting moves the window to the recent end, so the bound evicts
        // pages the traversal has passed rather than the ones it reads next.
        for (const pageNumber of pageNumbers) {
            cache.delete(pageNumber);
            const pageRaster = probed.then((rasters) => rasters.get(pageNumber));
            // A cancel rejects every page of the window; callers await only
            // the pages they read, so the rest must not go unhandled.
            pageRaster.catch(() => undefined);
            cache.set(pageNumber, pageRaster);
        }
        while (cache.size > SCAN_CLEANUP_STREAMING_BATCH_PAGES) {
            cache.delete(cache.keys().next().value!);
        }
    };
    const getPageRaster = (pageNumber: number) => {
        if (!cache.has(pageNumber)) {
            probeFrom(pageNumber);
        }
        return cache.get(pageNumber)!;
    };
    return {
        get detected() {
            return canProbe;
        },
        get documentDpi() {
            return documentDpi;
        },
        get compactLayeredPageCount() {
            return compactLayeredPageCount;
        },
        get compactLayeredPageCountComplete() {
            return !rasterProbeFailed && nextExpectedPageNumber > documentPageCount;
        },
        recordPageRaster,
        getPageRaster,
    };
}

async function inspectSourceDpiWithPageOps(input: {
    pdfPath: string;
    pageOpsBinary: string;
    log: TSourceDpiLog;
    signal?: AbortSignal;
    pages?: readonly number[];
    onProgress?: (completedPages: number, totalPages: number) => void;
    runCommand: TScanCleanupRunCommand;
}): Promise<{
    rows: IScanCleanupRasterRow[];
    incompletePages: number[];
    totalPages: number | null;
}> {
    const validPages = getUniqueValidPages(input.pages);
    const wholeDocument = input.pages === undefined;
    const sessionId = allocateInspectSessionId();
    let openedSession = false;
    let terminationUnproven = false;
    const rows: IScanCleanupRasterRow[] = [];
    const incompletePageSet = new Set<number>();
    const seenPages = new Set<number>();
    let totalPages: number | null = null;

    const runWindow = async (selectorArgs: string[], label: string) => {
        input.signal?.throwIfAborted();
        openedSession = true;
        const commandOptions: IScanCleanupRunCommandOptions = {
            commandLabel: `evb-pdf-page-ops(${label})`,
            timeoutMs: PAGE_OPS_INSPECT_TIMEOUT_MS,
            maxStdoutBytes: PAGE_OPS_INSPECT_MAX_STDOUT_BYTES,
            rejectOnStdoutTruncation: true,
            log: input.log,
            ...(input.signal === undefined ? {} : {signal: input.signal}),
        };
        const result = await input.runCommand(
            input.pageOpsBinary,
            ['inspect-scan-cleanup-pdf', '--input', input.pdfPath, ...selectorArgs, '--session-id', String(sessionId)],
            commandOptions,
        );
        return decodeInspectedScanCleanupDocument(JSON.parse(result.stdout) as unknown);
    };

    const collectPages = (inspected: IInspectedScanCleanupDocument) => {
        for (const page of inspected.pages) {
            seenPages.add(page.pageNumber);
            if (!page.rasterInventoryComplete) {
                incompletePageSet.add(page.pageNumber);
                continue;
            }
            // Emit raw (un-scaled by UserUnit) xPpi/yPpi; desktop OCR, image export,
            // and Scan Cleanup each apply `scalePdfSourceDpiForUserUnit` once.
            for (const use of page.rasterUses) {
                rows.push({
                    pageNumber: page.pageNumber,
                    type: use.kind,
                    width: use.widthPx,
                    height: use.heightPx,
                    bitsPerComponent: use.bitsPerComponent,
                    objectId: use.objectNumber,
                    xPpi: use.xPpi,
                    yPpi: use.yPpi,
                });
            }
        }
    };

    try {
        if (wholeDocument) {
            let completedPages = 0;
            let firstPage = 1;
            while (totalPages === null || firstPage <= totalPages) {
                const lastPage =
                    totalPages === null
                        ? firstPage + PAGE_OPS_INSPECT_WINDOW_PAGES - 1
                        : Math.min(totalPages, firstPage + PAGE_OPS_INSPECT_WINDOW_PAGES - 1);
                const inspected = await runWindow(
                    ['--pages-range', `${String(firstPage)}:${String(lastPage)}`],
                    `inspect-scan-cleanup-pdf,pages=${String(firstPage)}-${String(lastPage)}`,
                );
                totalPages = inspected.pageCount;
                if (totalPages === 0) {
                    break;
                }
                collectPages(inspected);
                completedPages += inspected.pages.length;
                input.onProgress?.(completedPages, totalPages);
                firstPage = lastPage + 1;
            }
            if (totalPages !== null) {
                for (let pageNumber = 1; pageNumber <= totalPages; pageNumber += 1) {
                    if (!seenPages.has(pageNumber)) {
                        incompletePageSet.add(pageNumber);
                    }
                }
            }
        } else {
            let completedPages = 0;
            for (let offset = 0; offset < validPages.length; offset += PAGE_OPS_INSPECT_WINDOW_PAGES) {
                const windowPages = validPages.slice(offset, offset + PAGE_OPS_INSPECT_WINDOW_PAGES);
                const inspected = await runWindow(
                    ['--pages', windowPages.join(',')],
                    `inspect-scan-cleanup-pdf,pages=${String(windowPages[0])}-${String(windowPages.at(-1))}`,
                );
                totalPages = inspected.pageCount;
                collectPages(inspected);
                completedPages += windowPages.length;
                input.onProgress?.(completedPages, validPages.length);
            }
            for (const pageNumber of validPages) {
                if (!seenPages.has(pageNumber)) {
                    incompletePageSet.add(pageNumber);
                }
            }
        }
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
            terminationUnproven = true;
        }
        throw error;
    } finally {
        if (openedSession && !terminationUnproven) {
            await Promise.resolve(
                input.runCommand(
                    input.pageOpsBinary,
                    ['inspect-scan-cleanup-pdf', '--input', input.pdfPath, '--close-session', String(sessionId)],
                    {
                        commandLabel: 'evb-pdf-page-ops(inspect-scan-cleanup-pdf:close)',
                        timeoutMs: 5_000,
                        maxStdoutBytes: 1024,
                        log: input.log,
                    },
                ),
            ).catch((closeError: unknown) => {
                if (getUnprovenNativeTerminationDetail(closeError) !== undefined) {
                    throw closeError;
                }
            });
        }
    }

    return {
        rows,
        incompletePages: [...incompletePageSet].sort((left, right) => left - right),
        totalPages,
    };
}

export async function detectSourceDpiDetails(
    pdfPath: string,
    log: TSourceDpiLog,
    signal?: AbortSignal,
    pages?: readonly number[],
    onProgress?: (completedPages: number, totalPages: number) => void,
    runCommand?: TScanCleanupRunCommand,
    options?: IDetectSourceDpiOptions,
): Promise<ISourceDpiDetectionResult> {
    if (signal?.aborted) {
        throw signal.reason instanceof Error ? signal.reason : new Error('PDF DPI detection aborted');
    }
    const pageOpsBinary =
        options?.pdfPageOpsBinary !== undefined ? (options.pdfPageOpsBinary ?? undefined) : resolveDefaultPdfPageOpsWasmPath();
    if (pageOpsBinary === undefined) {
        const emptyResult = toScanCleanupPageRasterSource(
            {
                documentDpi: null,
                rasterByPage: new Map(),
            },
            false,
        );
        const requested = getUniqueValidPages(pages);
        incompletePagesByResult.set(emptyResult, requested.length > 0 ? requested : [1]);
        return emptyResult;
    }
    if (runCommand === undefined) {
        throw new Error('PDF DPI detection requires a command runner');
    }

    const inspected = await inspectSourceDpiWithPageOps({
        pdfPath,
        pageOpsBinary,
        log,
        ...(signal === undefined ? {} : {signal}),
        ...(pages === undefined ? {} : {pages}),
        ...(onProgress === undefined ? {} : {onProgress}),
        runCommand,
    });
    const reduced = reduceScanCleanupRasterRows(inspected.rows);
    const completeWholeDocument = pages === undefined && inspected.incompletePages.length === 0 && (inspected.totalPages ?? 0) > 0;
    const result = toScanCleanupPageRasterSource(reduced, completeWholeDocument);
    if (inspected.incompletePages.length > 0) {
        incompletePagesByResult.set(result, inspected.incompletePages);
    } else if (pages === undefined && (inspected.totalPages ?? 0) === 0) {
        incompletePagesByResult.set(result, [1]);
    }
    return result;
}

export async function detectSourceDpi(
    pdfPath: string,
    log: TSourceDpiLog,
    signal?: AbortSignal,
    pages?: readonly number[],
    runCommand?: TScanCleanupRunCommand,
    options?: IDetectSourceDpiOptions,
) {
    return (await detectSourceDpiDetails(pdfPath, log, signal, pages, undefined, runCommand, options)).documentDpi;
}
